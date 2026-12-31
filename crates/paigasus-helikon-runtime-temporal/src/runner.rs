//! The client-side durable [`Runner`]
//! implementation.
//!
//! [`TemporalRunner`] implements
//! [`paigasus_helikon_core::Runner`] by starting the durable agent-loop
//! workflow (the crate-internal `workflow` module) on a Temporal task queue,
//! awaiting its total [`crate::payloads::DurableRunOutcome`], and mapping that
//! onto the runner boundary via this crate's `error::outcome_to_run_result`.
//! The agent itself executes on the **worker**
//! ([`crate::worker::TemporalAgentWorker`]); this runner never runs the agent
//! locally — it only needs [`paigasus_helikon_core::Agent::name`] to address
//! the registered agent and to seed the session recorder.
//!
//! # Deferred tool calls
//!
//! `TemporalRunner` does not support deferred tool calls. It clears the
//! deferral flag of the run context, so a `Defer` decision becomes a `Deny`. It
//! rejects an input with resolutions, and a session with open deferrals, with
//! `RunError::InvalidResume`. It does not record a lost session write in a
//! `SessionWriteSlot`.
//!
//! # Server outages
//!
//! A failed wait for the result does not end the run at once. The runner probes
//! the server and waits again, with a time limit for each outage. See
//! [`with_outage_limit`](crate::runner::TemporalRunnerConfig::with_outage_limit).
//! If the runner cannot read how
//! the workflow ended, the error is
//! [`RunOutcomeUnknown`](crate::error::RunOutcomeUnknown). The crate
//! documentation, section "Server Outages", gives the details.
//!
//! # Session semantics (mirrors `TokioRunner`)
//!
//! `run`/`run_streamed` load persisted history and seed the conversation as
//! `history ++ input.messages` (the session owns history, `input` is the new
//! turn). When the input has no turn item, and the history ends with an
//! assistant message or holds only `System` items, the run adds a "Continue."
//! user message to the model request. The session does not store it.
//!
//! The runner finalizes the run's events into the session after **each** end of
//! a run: success, agent failure, cancellation, timeout or infrastructure error.
//! The write can be lost if the process stops, or if the task of a streamed run
//! panics. It is also lost if the caller drops the future of `run`, or of a
//! buffered `run_streamed`, before it completes. A session read failure is a
//! hard error (the run cannot faithfully resume from an unreadable session);
//! session writes are best-effort.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt as _};
use paigasus_helikon_core::{
    open_deferrals, seed_conversation, Agent, AgentEvent, AgentInput, CancellationToken,
    FailureSlot, InvalidResume, RunConfig, RunContext, RunError, RunErrorSlot, RunInterrupt,
    RunResult, RunResultStreaming, Runner, Session, SessionEvent, SessionRecorder,
};
use temporalio_client::errors::WorkflowInteractionError;
use temporalio_client::{
    Client, QueryRejectCondition, RetryOptions, RpcOptions, WorkflowCancelOptions,
    WorkflowDescribeOptions, WorkflowGetResultOptions, WorkflowHandle, WorkflowQueryOptions,
    WorkflowStartOptions,
};
use temporalio_common::HasWorkflowDefinition;
use tokio::sync::mpsc;
use tracing::Instrument as _;

use crate::error::outcome_to_run_result;
use crate::live::{
    await_run, classify, classify_cancel, drive, guarded_stream, CancelFailure, LivePoll, LiveTail,
    QueryFailure, StreamedRun, WorkflowRun,
};
use crate::outage::{
    classify_probe, classify_result, OutagePolicy, RunIds, WaitFailure, DEFAULT_OUTAGE_LIMIT,
};
use crate::payloads::{
    DriverConfig, DurableRunOutcome, LiveEventsPage, LiveEventsQuery, WorkflowInput,
};
use crate::workflow::DurableAgentWorkflow;

/// The timeout of one `live_events` query RPC.
const LIVE_QUERY_TIMEOUT: Duration = Duration::from_secs(5);

/// The number of SDK tries of one wait for the result.
///
/// It hides a short connection loss. More tries take longer than 10 s for a
/// server that refuses each call, and the outage then has no limit.
// The times in the crate docs, section "Server Outages", depend on this value.
const RESULT_TRIES: usize = 3;

/// The workflow handle of one started run.
struct SdkRun {
    handle: WorkflowHandle<Client, <DurableAgentWorkflow as HasWorkflowDefinition>::Run>,
}

#[async_trait]
impl WorkflowRun for SdkRun {
    async fn result(&self, sdk_retries: bool) -> Result<DurableRunOutcome, WaitFailure> {
        let options = if sdk_retries {
            WorkflowGetResultOptions::default()
        } else {
            let retry_options = RetryOptions::builder()
                .max_retries(RESULT_TRIES)
                .max_elapsed_time(None)
                .build();
            let rpc_options = RpcOptions::builder().retry_options(retry_options).build();
            WorkflowGetResultOptions::builder()
                .rpc_options(rpc_options)
                .build()
        };
        self.handle
            .get_result(options)
            .await
            .map_err(|e| classify_result(&e))
    }

    /// The probe is a `describe` request, because its reply is small. A page of
    /// the history can be so large that the probe times out. Only the wait reads
    /// the result, so a success does not use the reply.
    async fn probe(&self) -> Result<(), WaitFailure> {
        let rpc_options = RpcOptions::builder()
            .retry_options(RetryOptions::no_retries())
            .build();
        let options = WorkflowDescribeOptions::builder()
            .rpc_options(rpc_options)
            .build();
        match self.handle.describe(options).await {
            // The server also answered if the SDK cannot decode the reply.
            Ok(_) | Err(WorkflowInteractionError::PayloadConversion(_)) => Ok(()),
            Err(e) => Err(classify_probe(&e)),
        }
    }

    fn ids(&self) -> RunIds {
        let info = self.handle.info();
        RunIds {
            workflow_id: info.workflow_id.clone(),
            run_id: info.run_id.clone(),
        }
    }

    async fn cancel(&self, request_id: &str) -> Result<(), CancelFailure> {
        let options = WorkflowCancelOptions::builder()
            .request_id(request_id)
            .build();
        self.handle
            .cancel(options)
            .await
            .map_err(|e| classify_cancel(&e))
    }

    async fn live_events(&self, offset: u64) -> Result<LiveEventsPage, QueryFailure> {
        let rpc_options = RpcOptions::builder()
            .timeout(LIVE_QUERY_TIMEOUT)
            .retry_options(RetryOptions::no_retries())
            .build();
        let options = WorkflowQueryOptions::builder()
            .reject_condition(QueryRejectCondition::NotOpen)
            .rpc_options(rpc_options)
            .build();
        self.handle
            .query(
                DurableAgentWorkflow::live_events,
                LiveEventsQuery { offset },
                options,
            )
            .await
            .map_err(|e| classify(&e))
    }
}

/// What a run has after the steps before the workflow start.
struct PreparedRun<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    /// The context of the caller. Each run path holds it until the end of the
    /// run. The user context can hold a guard, for example a `DropGuard` of
    /// the cancel token.
    context: RunContext<Ctx>,
    input: WorkflowInput,
    timeout: Option<Duration>,
    cancel: CancellationToken,
    session: Arc<dyn Session>,
    recorder: Arc<Mutex<SessionRecorder>>,
}

/// Configuration for a [`TemporalRunner`].
///
/// `#[non_exhaustive]`: construct via [`TemporalRunnerConfig::new`] and the
/// `with_*` builder methods, not a struct literal — this keeps adding a field
/// (e.g. the private `ctx_seed`) a non-breaking change.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct TemporalRunnerConfig {
    /// Task queue the durable workflow (and its worker) are served on. Must
    /// match the task queue the [`crate::worker::TemporalAgentWorker`] polls.
    pub task_queue: String,
    /// Workflow id assigned per run.
    ///
    /// `None` (the default) mints a fresh `helikon-run-{uuid-v4}` per run,
    /// client-side. Set this only when the caller needs a deterministic
    /// workflow id (e.g. idempotent start / dedup); reusing the same id across
    /// concurrent runs is a Temporal id-reuse conflict.
    pub workflow_id: Option<String>,
    /// Backstop margin added to `RunConfig::timeout` when setting the hard
    /// Temporal **workflow-execution** timeout.
    ///
    /// The run deadline itself is a durable timer *inside* the workflow (so an
    /// expiry returns `TimedOut` with events-so-far); this execution timeout is
    /// only a safety backstop above it and would discard the outcome, so it is
    /// set generously above the durable timer. Default 60s.
    pub execution_timeout_margin: Duration,
    /// Optional request-scoped seed forwarded to the worker's seeded ctx
    /// factory. Private: set via [`Self::with_ctx_seed`]. Default `None`.
    ctx_seed: Option<serde_json::Value>,
    /// The poll limits of live events. `None` turns live delivery off.
    live_poll: Option<LivePoll>,
    /// The time limit of one server outage. Zero turns the recovery off.
    outage_limit: Duration,
}

impl TemporalRunnerConfig {
    /// Construct a config for `task_queue` with the default workflow-id policy
    /// (`helikon-run-{uuid}`) and a 60s execution-timeout margin.
    pub fn new(task_queue: impl Into<String>) -> Self {
        Self {
            task_queue: task_queue.into(),
            workflow_id: None,
            execution_timeout_margin: Duration::from_secs(60),
            ctx_seed: None,
            live_poll: Some(LivePoll::default()),
            outage_limit: DEFAULT_OUTAGE_LIMIT,
        }
    }

    /// Attach a request-scoped seed forwarded (explicitly) to the worker's
    /// seeded ctx factory for every run this config drives. Recorded in
    /// Temporal history — keep it small and secret-free.
    pub fn with_ctx_seed(mut self, seed: serde_json::Value) -> Self {
        self.ctx_seed = Some(seed);
        self
    }

    /// Set the limits of the interval between two polls for live events.
    ///
    /// [`Runner::run_streamed`] polls the workflow for new events. The interval
    /// starts at `min`. It grows to `max` while no new events arrive. The
    /// defaults are 250 ms and 2 s. `min` is at least 50 ms. `max` is at least
    /// `min`. This method also turns live events on again after
    /// [`Self::without_live_events`].
    pub fn with_live_poll_interval(mut self, min: Duration, max: Duration) -> Self {
        self.live_poll = Some(LivePoll::new(min, max));
        self
    }

    /// Set the time limit of one server outage. The default is 5 minutes.
    ///
    /// When the wait for the result fails with an error, the runner probes the
    /// server and waits again. The limit applies to one outage, not to the sum
    /// of all outages. It starts at the first error. At the limit, the run ends
    /// with [`RunOutcomeUnknown`](crate::error::RunOutcomeUnknown).
    ///
    /// The limit does not stop a wait in progress. A wait of 10 s or more ends
    /// the outage, and the next error starts a new limit. A shorter wait does
    /// not, so the run can end up to 10 s after the limit.
    ///
    /// Two errors can end the run before the limit. An unreadable result ends it
    /// at once. `NotFound` ends it at the first `NotFound` that comes 30 s or
    /// more after the first one. A transient error,
    /// or the end of the outage, starts these 30 s again.
    ///
    /// Zero turns this loop off. The runner then waits one time, with the retry
    /// options of the connection. An RPC error of this wait also gives
    /// `RunOutcomeUnknown`.
    ///
    /// The server can refuse the cancel request of a run. The runner sends the
    /// request again for the time of this limit, but not for less than 30 s.
    ///
    /// [`Runner::run`] can thus return later than [`RunConfig::timeout`],
    /// because that timeout is a timer in the workflow.
    pub fn with_outage_limit(mut self, limit: Duration) -> Self {
        self.outage_limit = limit;
        self
    }

    /// Turn live events off.
    ///
    /// [`Runner::run_streamed`] then returns the stream only after the end of
    /// the run and the session write.
    pub fn without_live_events(mut self) -> Self {
        self.live_poll = None;
        self
    }
}

/// A durable, Temporal-backed [`Runner`].
///
/// Holds a connected [`temporalio_client::Client`] and a
/// [`TemporalRunnerConfig`]; each `run` starts one durable workflow execution
/// on the configured task queue. Construct via [`TemporalRunner::new`].
///
/// # Turn checkpoint
///
/// `TemporalRunner` does not support the turn checkpoint. The workflow builds
/// its own run context, so a checkpoint on the context that the caller passes
/// to `run` never runs. The runner logs a warning when it ignores one.
pub struct TemporalRunner {
    client: Client,
    config: TemporalRunnerConfig,
}

impl TemporalRunner {
    /// Build a runner from a connected client and its configuration.
    pub fn new(client: Client, config: TemporalRunnerConfig) -> Self {
        Self { client, config }
    }

    /// Run the durable workflow to completion. A fired cancel token requests
    /// cooperative workflow cancellation, after which the workflow still
    /// returns a total (`Cancelled`) outcome.
    async fn run_workflow(
        &self,
        input: WorkflowInput,
        timeout: Option<Duration>,
        cancel: CancellationToken,
    ) -> Result<DurableRunOutcome, RunError> {
        let run = self.start(input, timeout).await?;
        let outage = OutagePolicy::new(self.config.outage_limit);
        await_run(&run, &cancel, outage, None).await
    }

    /// Start the durable workflow of one run. The future owns all that it
    /// needs, so a spawned task can await it.
    fn start(
        &self,
        input: WorkflowInput,
        timeout: Option<Duration>,
    ) -> impl Future<Output = Result<SdkRun, RunError>> + Send + 'static {
        // Workflow id is minted client-side (never inside the workflow, which
        // must stay deterministic).
        let workflow_id = self
            .config
            .workflow_id
            .clone()
            .unwrap_or_else(|| format!("helikon-run-{}", uuid::Uuid::new_v4()));

        let execution_timeout =
            timeout.map(|d| d.saturating_add(self.config.execution_timeout_margin));
        let start_opts = WorkflowStartOptions::new(self.config.task_queue.clone(), workflow_id)
            .maybe_execution_timeout(execution_timeout)
            .build();

        let client = self.client.clone();
        async move {
            let handle = client
                .start_workflow(DurableAgentWorkflow::run, input, start_opts)
                .await
                .map_err(|e| {
                    RunError::Other(anyhow::anyhow!("failed to start temporal workflow: {e}"))
                })?;
            Ok(SdkRun { handle })
        }
    }

    /// The steps of a run before the workflow start. An `Err` is a deferred
    /// resume or a session read failure.
    async fn prepare<Ctx>(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        input: AgentInput,
        config: RunConfig,
    ) -> Result<PreparedRun<Ctx>, RunError>
    where
        Ctx: Send + Sync + 'static,
    {
        let timeout = config.timeout;
        let max_turns = config.max_turns;
        let parallel_tool_call_limit = config.parallel_tool_call_limit;

        // The workflow rebuilds its own context, so a host checkpoint on this
        // context never reaches the agent loop. Tell the host.
        if ctx.turn_checkpoint().is_some() {
            tracing::warn!(
                target: "paigasus::runtime_temporal::runner",
                "turn checkpoint is not supported by this runtime; ignored"
            );
        }

        let ctx = restrict_unsupported_run_features(ctx).with_run_config(config);
        let cancel = ctx.cancel().clone();
        let session = ctx.session().clone();

        // This runner cannot resume deferred calls. Reject a resume before
        // anything is recorded.
        let events = session
            .events(None)
            .await
            .map_err(|e| RunError::Other(anyhow::Error::new(e)))?;
        reject_deferred_resume(&events, &input)?;

        // Session read failure is a hard error (mirrors `TokioRunner`).
        let (merged, recorder) = load_and_record(&session, agent.name(), input).await?;

        let input = WorkflowInput {
            agent_name: agent.name().to_owned(),
            conversation: merged.messages,
            config: DriverConfig {
                max_turns,
                parallel_tool_call_limit: parallel_tool_call_limit.map(|n| n.get()),
            },
            timeout_ms: timeout.map(|d| d.as_millis() as u64),
            ctx_seed: self.config.ctx_seed.clone(),
        };

        Ok(PreparedRun {
            context: ctx,
            input,
            timeout,
            cancel,
            session,
            recorder,
        })
    }

    /// The buffered run path of [`Runner::run`] and of
    /// [`Runner::run_streamed`] without live events.
    ///
    /// Returns the run's events plus its mapped terminal result. The outer
    /// `Err` is reserved for a failure before the run starts; every other exit
    /// — including workflow start/await infrastructure failures — finalizes the
    /// session recorder and reports its outcome as the inner `Result`.
    async fn run_inner<Ctx>(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        input: AgentInput,
        config: RunConfig,
    ) -> Result<(Vec<AgentEvent>, Result<RunResult, RunError>), RunError>
    where
        Ctx: Send + Sync + 'static,
    {
        let PreparedRun {
            context: _context,
            input,
            timeout,
            cancel,
            session,
            recorder,
        } = self.prepare(agent, ctx, input, config).await?;

        match self.run_workflow(input, timeout, cancel).await {
            Ok(outcome) => {
                record_and_finalize(&session, &recorder, &outcome.events).await;
                let events = outcome.events.clone();
                Ok((events, outcome_to_run_result(outcome)))
            }
            Err(infra) => {
                // Infra failure: still finalize (the recorder holds this turn's
                // new-turn input) before surfacing the error.
                finalize(&session, &recorder).await;
                Ok((Vec::new(), Err(infra)))
            }
        }
    }
}

#[async_trait]
impl<Ctx> Runner<Ctx> for TemporalRunner
where
    Ctx: Send + Sync + 'static,
{
    async fn run(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        input: AgentInput,
        config: RunConfig,
    ) -> Result<RunResult, RunError> {
        let (_events, result) = self.run_inner(agent, ctx, input, config).await?;
        result
    }

    /// Returns before the run ends. The stream then gives the events while the
    /// workflow runs, one turn at a time. It gives no token deltas. The session
    /// is written before the stream shows the terminal event. With
    /// [`TemporalRunnerConfig::without_live_events`], this method returns only
    /// after the end of the run and the session write.
    ///
    /// A dropped stream does not stop the run. To stop the run, cancel the token
    /// of the context. The crate documentation, section "Live Events", gives the
    /// limits and the cost. The section "Server Outages" tells what occurs when
    /// the server does not answer.
    ///
    /// An outer `Err` is a session read failure, an input that resumes deferred
    /// tool calls, or a session with open deferrals. A failed start of the
    /// workflow ends the stream with `RunFailed`.
    ///
    /// On a failed run a terminal `RunFailed` event is present whenever the
    /// durable log did not already end in a terminal. An agent failure is also
    /// wired into the returned handle's [`FailureSlot`], so
    /// [`RunResultStreaming::collect`] surfaces the typed [`RunError::Agent`] —
    /// matching `TokioRunner`. An infrastructure failure goes into its
    /// [`RunErrorSlot`], so `collect` returns the [`RunError::Other`] of the
    /// runner, for example with a
    /// [`RunOutcomeUnknown`](crate::error::RunOutcomeUnknown). Cancellation and
    /// timeout leave the two slots empty. `collect` then returns
    /// [`RunError::Other`] with the text of the terminal frame, as
    /// `TokioRunner` does for an interrupt. This applies only when the stream
    /// ends in a failed state; if the durable log already ended in a successful
    /// terminal state, that outcome is returned as `Ok` instead.
    async fn run_streamed(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        input: AgentInput,
        config: RunConfig,
    ) -> Result<RunResultStreaming, RunError> {
        let Some(poll) = self.config.live_poll else {
            let (events, result) = self.run_inner(agent, ctx, input, config).await?;
            return Ok(into_streaming(events, result));
        };

        let PreparedRun {
            context,
            input,
            timeout,
            cancel,
            session,
            recorder,
        } = self.prepare(agent, ctx, input, config).await?;
        let failure = FailureSlot::new();
        let run_error = RunErrorSlot::new();
        let (tx, rx) = mpsc::unbounded_channel();
        // The run owns the context. It thus lives until the end of the run, also
        // when the consumer drops the stream.
        let run = StreamedRun {
            context,
            session,
            recorder,
            cancel,
            failure: failure.clone(),
            run_error: run_error.clone(),
            outage: OutagePolicy::new(self.config.outage_limit),
            tail: LiveTail {
                poll,
                tx,
                sent: Vec::new(),
            },
        };
        let task = drive(self.start(input, timeout), run);
        tokio::spawn(task.instrument(tracing::Span::current()));
        Ok(RunResultStreaming::with_failure(guarded_stream(rx), failure).with_run_error(run_error))
    }
}

/// The terminal frame [`Runner::run_streamed`] synthesizes when a run ends
/// without one of its own, or `None` when the run succeeded.
///
/// Cancellation and timeout render through [`RunInterrupt::terminal_event`],
/// **not** through [`RunError`]'s `Display`. The two disagree — `RunError::Cancelled`
/// displays as `"cancelled"` while the canonical synthesized frame says
/// `"run cancelled"` — so going through `Display` here would make this runner emit
/// different text than `TokioRunner` for the same event. One rendering, one place
/// (SMA-422, SMA-515).
fn synthetic_terminal_event(result: &Result<RunResult, RunError>) -> Option<AgentEvent> {
    match result {
        Ok(_) => None,
        Err(RunError::Agent(err)) => Some(AgentEvent::RunFailed {
            error: err.to_string(),
        }),
        Err(RunError::Cancelled) => Some(RunInterrupt::Cancelled.terminal_event()),
        Err(RunError::Timeout) => Some(RunInterrupt::TimedOut.terminal_event()),
        // `RunError` is `#[non_exhaustive]` and foreign, so this arm is required.
        // Infrastructure failures have no canonical interrupt text; their own
        // message is the most informative thing available. Not a `RunInterrupt`,
        // so the frame is built here rather than in core.
        Err(other) => Some(AgentEvent::RunFailed {
            error: other.to_string(),
        }),
    }
}

/// Append `event` as the run's terminal frame, unless the durable event log
/// already ends in one.
///
/// The guard is load-bearing (SMA-422, closing SMA-421): a status that mapped to
/// `Err` while the event log ended in `RunCompleted` must not append a second
/// terminal. It tests for *any* terminal via [`AgentEvent::is_terminal`], not
/// just `RunFailed`.
fn append_synthetic_terminal(events: &mut Vec<AgentEvent>, event: Option<AgentEvent>) {
    if let Some(event) = event {
        if !events.last().is_some_and(AgentEvent::is_terminal) {
            events.push(event);
        }
    }
}

/// Wire `result` into the terminal state of a streamed run: set the slot
/// of the error and add the terminal frame that `events` does not have.
pub(crate) fn seal_events(
    events: &mut Vec<AgentEvent>,
    result: Result<RunResult, RunError>,
    failure: &FailureSlot,
    run_error: &RunErrorSlot,
) {
    let terminal = synthetic_terminal_event(&result);
    // Move the structured error into its slot. The event itself was already
    // rendered above. An interrupt sets no slot.
    match result {
        Err(RunError::Agent(err)) => failure.set(err),
        Err(err @ RunError::Other(_)) => run_error.set(err),
        _ => {}
    }

    // `collect()` only reads the slots once it observes a terminal
    // `RunFailed` in the stream. The durable event log already carries one
    // for `AgentFailed` runs; synthesize one for the terminal states that do
    // not (cancellation/timeout/infra), so a failed run never collects as
    // `Ok`. `append_synthetic_terminal` owns the guard that stops this from
    // appending a *second* terminal (SMA-422).
    append_synthetic_terminal(events, terminal);
}

/// Assemble the durable run's `(events, result)` into the handle
/// [`Runner::run_streamed`] returns. Pure, so the whole assembly is unit-tested
/// without a Temporal server (SMA-516).
fn into_streaming(
    mut events: Vec<AgentEvent>,
    result: Result<RunResult, RunError>,
) -> RunResultStreaming {
    let failure = FailureSlot::new();
    let run_error = RunErrorSlot::new();
    seal_events(&mut events, result, &failure, &run_error);

    RunResultStreaming::with_failure(stream::iter(events).boxed(), failure)
        .with_run_error(run_error)
}

/// Snapshot the session into the merged input and seed a recorder with the
/// run's new-turn messages. A read failure is a hard error: the run cannot
/// faithfully resume from an unreadable session. (Mirrors
/// `TokioRunner::load_and_record`.)
///
/// The merged messages are the history, then the new input. When the input has
/// no turn item, and the history ends with an assistant message or holds only
/// `System` items, the merged messages end with a "Continue." user message.
/// The recorder never stores that message.
async fn load_and_record(
    session: &Arc<dyn Session>,
    agent_name: &str,
    input: AgentInput,
) -> Result<(AgentInput, Arc<Mutex<SessionRecorder>>), RunError> {
    let snapshot = session
        .snapshot()
        .await
        .map_err(|e| RunError::Other(anyhow::Error::new(e)))?;
    let mut recorder = SessionRecorder::new(agent_name);
    recorder.record_input(&input.messages);

    let mut merged = AgentInput::new();
    merged.messages = seed_conversation(snapshot.messages, input.messages);
    Ok((merged, Arc::new(Mutex::new(recorder))))
}

/// Clear the run features this runner does not support.
///
/// `TemporalRunner` does not support deferred tool calls. It clears the flag,
/// so a `Defer` decision becomes a `Deny`, and logs one warning when the flag
/// was set.
fn restrict_unsupported_run_features<Ctx>(ctx: RunContext<Ctx>) -> RunContext<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    if ctx.deferred_tool_calls_enabled() {
        tracing::warn!(
            target: "paigasus::runtime_temporal::runner",
            "TemporalRunner does not support deferred tool calls; the flag is cleared and a Defer becomes a Deny"
        );
        return ctx.with_deferred_tool_calls(false);
    }
    ctx
}

/// Reject an input that resumes deferred tool calls.
///
/// Returns `Err(RunError::InvalidResume(InvalidResume::ResumeUnsupported))`
/// when the input has resolutions or the log has open deferrals.
fn reject_deferred_resume(events: &[SessionEvent], input: &AgentInput) -> Result<(), RunError> {
    if !input.resolutions().is_empty() || !open_deferrals(events).is_empty() {
        return Err(RunError::InvalidResume(InvalidResume::ResumeUnsupported));
    }
    Ok(())
}

/// Record all events of the outcome, then finalize.
pub(crate) async fn record_and_finalize(
    session: &Arc<dyn Session>,
    recorder: &Arc<Mutex<SessionRecorder>>,
    events: &[AgentEvent],
) {
    {
        let mut rec = recorder.lock().expect("session recorder mutex poisoned");
        for event in events {
            rec.observe(event);
        }
    }
    finalize(session, recorder).await;
}

/// Post-run finalization: drain the recorder and append the run's events.
/// Persistence is best-effort — an append error is logged, never propagated.
/// (Mirrors `TokioRunner::finalize`.)
pub(crate) async fn finalize(session: &Arc<dyn Session>, recorder: &Arc<Mutex<SessionRecorder>>) {
    let events = recorder
        .lock()
        .expect("session recorder mutex poisoned")
        .drain();
    if let Err(e) = session.append(&events).await {
        tracing::warn!(
            target: "paigasus::runtime_temporal::runner",
            error = %e,
            "session persistence failed during finalize; run outcome unaffected"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{OutcomeUnknownReason, RunOutcomeUnknown};
    use paigasus_helikon_core::{
        AgentError, ContentPart, HookRegistry, Item, MemorySession, PendingToolCall, TokenUsage,
        ToolResolution, TracerHandle,
    };

    /// Unwrap a synthesized terminal to its message, asserting the variant on
    /// the way through — something the old `-> Option<String>` signature made
    /// impossible.
    fn terminal_text(ev: Option<AgentEvent>) -> Option<String> {
        match ev {
            Some(AgentEvent::RunFailed { error }) => Some(error),
            Some(other) => panic!("synthesized terminal must be RunFailed, got {other:?}"),
            None => None,
        }
    }

    fn deferred(id: &str) -> SessionEvent {
        SessionEvent::tool_deferred(&PendingToolCall::new(
            format!("d-{id}"),
            id,
            "refund",
            serde_json::json!({}),
            "approve?",
            Vec::new(),
        ))
    }

    fn call(id: &str) -> SessionEvent {
        SessionEvent::tool_called(id, "refund", serde_json::json!({}))
    }

    #[test]
    fn rejects_resolutions() {
        let input = AgentInput::new().with_resolution("d-c1", ToolResolution::Approved);
        let err = reject_deferred_resume(&[], &input).unwrap_err();
        assert!(matches!(
            err,
            RunError::InvalidResume(InvalidResume::ResumeUnsupported)
        ));
    }

    #[test]
    fn rejects_an_open_deferral() {
        let events = [call("c1"), deferred("c1")];
        let err = reject_deferred_resume(&events, &AgentInput::new()).unwrap_err();
        assert!(matches!(
            err,
            RunError::InvalidResume(InvalidResume::ResumeUnsupported)
        ));
    }

    #[test]
    fn accepts_a_clean_log() {
        assert!(reject_deferred_resume(&[], &AgentInput::new()).is_ok());
    }

    #[test]
    fn accepts_a_closed_deferral() {
        let events = [
            call("c1"),
            deferred("c1"),
            SessionEvent::tool_returned("c1", Vec::new()),
        ];
        assert!(reject_deferred_resume(&events, &AgentInput::new()).is_ok());
    }

    fn test_ctx() -> RunContext<()> {
        RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()),
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
    }

    #[test]
    fn restrict_clears_the_deferral_flag() {
        let ctx = test_ctx().with_deferred_tool_calls(true);
        assert!(ctx.deferred_tool_calls_enabled());
        assert!(!restrict_unsupported_run_features(ctx).deferred_tool_calls_enabled());
    }

    #[test]
    fn restrict_passes_a_context_without_the_flag() {
        let ctx = restrict_unsupported_run_features(test_ctx());
        assert!(!ctx.deferred_tool_calls_enabled());
    }

    #[test]
    fn with_ctx_seed_stores_seed() {
        let cfg =
            TemporalRunnerConfig::new("q").with_ctx_seed(serde_json::json!({"tenant": "acme"}));
        assert_eq!(cfg.ctx_seed, Some(serde_json::json!({"tenant": "acme"})));
    }

    #[test]
    fn ctx_seed_defaults_none() {
        assert_eq!(TemporalRunnerConfig::new("q").ctx_seed, None);
    }

    fn poll(min_ms: u64, max_ms: u64) -> Option<LivePoll> {
        Some(LivePoll {
            min: Duration::from_millis(min_ms),
            max: Duration::from_millis(max_ms),
        })
    }

    fn with_poll(min_ms: u64, max_ms: u64) -> TemporalRunnerConfig {
        TemporalRunnerConfig::new("q")
            .with_live_poll_interval(Duration::from_millis(min_ms), Duration::from_millis(max_ms))
    }

    #[test]
    fn the_outage_limit_has_a_default_and_is_stored() {
        assert_eq!(
            TemporalRunnerConfig::new("q").outage_limit,
            Duration::from_secs(300)
        );
        let config = TemporalRunnerConfig::new("q").with_outage_limit(Duration::from_secs(7));
        assert_eq!(config.outage_limit, Duration::from_secs(7));
    }

    #[test]
    fn live_events_are_on_by_default() {
        assert_eq!(TemporalRunnerConfig::new("q").live_poll, poll(250, 2000));
    }

    #[test]
    fn the_poll_interval_is_stored_with_its_limits() {
        assert_eq!(with_poll(100, 500).live_poll, poll(100, 500));
        assert_eq!(with_poll(1, 500).live_poll, poll(50, 500));
        assert_eq!(with_poll(1000, 500).live_poll, poll(1000, 1000));
    }

    #[test]
    fn live_events_can_go_off_and_on_again() {
        let off = TemporalRunnerConfig::new("q").without_live_events();
        assert_eq!(off.live_poll, None);
        let on = off.with_live_poll_interval(Duration::from_millis(100), Duration::from_secs(1));
        assert_eq!(on.live_poll, poll(100, 1000));
    }

    /// A cancelled run's synthesized terminal must carry the *canonical*
    /// interrupt text, so this runner and `TokioRunner` are indistinguishable
    /// to a stream consumer. Routing through `RunError`'s `Display` instead
    /// would silently emit "cancelled" here and "run cancelled" there.
    #[test]
    fn cancelled_renders_the_canonical_interrupt_message() {
        let message = terminal_text(synthetic_terminal_event(&Err(RunError::Cancelled)));
        assert_eq!(
            message.as_deref(),
            Some(RunInterrupt::Cancelled.terminal_message())
        );
        assert_eq!(message.as_deref(), Some("run cancelled"));
        assert_ne!(
            message,
            Some(RunError::Cancelled.to_string()),
            "must not fall through to RunError's Display, which says \"cancelled\""
        );
    }

    #[test]
    fn timed_out_renders_the_canonical_interrupt_message() {
        assert_eq!(
            terminal_text(synthetic_terminal_event(&Err(RunError::Timeout))).as_deref(),
            Some(RunInterrupt::TimedOut.terminal_message())
        );
    }

    #[test]
    fn success_synthesizes_no_terminal_event() {
        assert_eq!(
            terminal_text(synthetic_terminal_event(&Ok(RunResult::default()))),
            None,
            "a completed run already carries its own terminal"
        );
    }

    /// An agent failure keeps its own structured message rather than being
    /// flattened into an interrupt's canonical text.
    #[test]
    fn agent_failure_keeps_its_own_message() {
        let message = terminal_text(synthetic_terminal_event(&Err(RunError::Agent(
            AgentError::MaxTurnsExceeded(3),
        ))))
        .expect("an agent failure always has a message");
        assert!(
            message.contains('3'),
            "expected the AgentError's own text, got {message:?}"
        );
    }

    /// The SMA-421 regression guard: a durable log that already ends in a
    /// terminal must not gain a second one, even when the run's status mapped
    /// to `Err`. This test fails if the guard is dropped.
    #[test]
    fn guard_suppresses_a_second_terminal() {
        let mut events = vec![AgentEvent::RunCompleted {
            usage: TokenUsage::default(),
        }];
        append_synthetic_terminal(&mut events, Some(RunInterrupt::Cancelled.terminal_event()));
        assert_eq!(
            events.len(),
            1,
            "a log already ending in a terminal must not gain a second: {events:?}"
        );
        assert!(
            matches!(events[0], AgentEvent::RunCompleted { .. }),
            "the original terminal must survive untouched: {events:?}"
        );
    }

    #[test]
    fn guard_appends_when_the_log_has_no_terminal() {
        let mut events = vec![AgentEvent::TurnStarted { turn: 0 }];
        append_synthetic_terminal(&mut events, Some(RunInterrupt::TimedOut.terminal_event()));
        assert_eq!(
            events.len(),
            2,
            "a log with no terminal must receive the synthetic one: {events:?}"
        );
        assert_eq!(
            terminal_text(events.pop()).as_deref(),
            Some(RunInterrupt::TimedOut.terminal_message())
        );
    }

    #[test]
    fn no_event_appends_nothing() {
        let mut events = vec![AgentEvent::TurnStarted { turn: 0 }];
        append_synthetic_terminal(&mut events, None);
        assert_eq!(events.len(), 1, "None must be a no-op: {events:?}");

        let mut empty: Vec<AgentEvent> = Vec::new();
        append_synthetic_terminal(&mut empty, None);
        assert!(empty.is_empty(), "None must be a no-op on an empty log");
    }

    // ---- SMA-516: the assembled `RunResultStreaming` ----------------------
    //
    // `collect()` consumes the handle and drops its events on `Err`, and
    // `RunError` is not `Clone`. So every `Err` case builds its input twice:
    // one handle is drained for the frames, a fresh one is collected. Draining
    // and then collecting the SAME handle would see an empty stream and return
    // `Ok` for any input — a test that can never fail.

    type Input = (Vec<AgentEvent>, Result<RunResult, RunError>);

    /// Drain a handle's raw frames.
    async fn frames(streaming: RunResultStreaming) -> Vec<AgentEvent> {
        futures_util::StreamExt::collect::<Vec<_>>(streaming.events).await
    }

    /// Exactly one terminal, and it is the last frame.
    fn assert_one_terminal_last(frames: &[AgentEvent]) {
        assert_eq!(
            frames.iter().filter(|e| e.is_terminal()).count(),
            1,
            "exactly one terminal frame: {frames:?}"
        );
        assert!(
            frames.last().is_some_and(AgentEvent::is_terminal),
            "the terminal must be the last frame: {frames:?}"
        );
    }

    const UNKNOWN_AGENT: &str = "no agent named 'x' is registered on this worker";
    const INFRA: &str = "temporal workflow failed: boom";

    /// T1: the realistic agent failure — the driver already wrote `RunFailed`.
    fn agent_failure_with_terminal() -> Input {
        (
            vec![
                AgentEvent::TurnStarted { turn: 0 },
                AgentEvent::RunFailed {
                    error: AgentError::MaxTurnsExceeded(3).to_string(),
                },
            ],
            Err(RunError::Agent(AgentError::MaxTurnsExceeded(3))),
        )
    }

    /// T2: reachable today — `workflow.rs`'s `unknown_agent_outcome` returns
    /// `AgentFailed` with NO events (so do the driver's `Handoff` and
    /// unknown-`NextAction` arms). Both the synthetic frame and the slot are
    /// load-bearing here.
    fn agent_failure_without_terminal() -> Input {
        (
            Vec::new(),
            Err(RunError::Agent(AgentError::Other(anyhow::anyhow!(
                UNKNOWN_AGENT
            )))),
        )
    }

    fn interrupted(err: RunError) -> Input {
        (vec![AgentEvent::TurnStarted { turn: 0 }], Err(err))
    }

    /// T5: an infrastructure failure — `run_inner` returns no events.
    fn infra_failure() -> Input {
        (Vec::new(), Err(RunError::Other(anyhow::anyhow!(INFRA))))
    }

    /// T1. Fails if the slot is not set, if `new` replaces `with_failure`, if
    /// the guard is bypassed, or if the guard tests only `RunCompleted` or reads
    /// `events.first()` — the last two survive every SMA-515 guard test.
    #[tokio::test]
    async fn agent_failure_with_its_own_terminal_collects_the_typed_error() {
        let (events, result) = agent_failure_with_terminal();
        let frames = frames(into_streaming(events, result)).await;
        assert_eq!(
            frames.len(),
            2,
            "the log must pass through unchanged: {frames:?}"
        );
        assert!(matches!(frames[0], AgentEvent::TurnStarted { turn: 0 }));
        assert_one_terminal_last(&frames);

        let (events, result) = agent_failure_with_terminal();
        match into_streaming(events, result).collect().await {
            Err(RunError::Agent(AgentError::MaxTurnsExceeded(3))) => {}
            Err(other) => {
                panic!("expected the typed RunError::Agent(MaxTurnsExceeded(3)), got {other:?}")
            }
            Ok(_) => panic!("a failed run must never collect as Ok"),
        }
    }

    /// T2.
    #[tokio::test]
    async fn agent_failure_without_a_terminal_gets_one_and_the_typed_error() {
        let (events, result) = agent_failure_without_terminal();
        let frames = frames(into_streaming(events, result)).await;
        assert_eq!(frames.len(), 1, "one synthetic frame: {frames:?}");
        assert_one_terminal_last(&frames);
        match &frames[0] {
            AgentEvent::RunFailed { error } => assert_eq!(error, UNKNOWN_AGENT),
            other => panic!("the synthetic terminal must be RunFailed, got {other:?}"),
        }

        let (events, result) = agent_failure_without_terminal();
        match into_streaming(events, result).collect().await {
            Err(RunError::Agent(AgentError::Other(e))) => assert_eq!(e.to_string(), UNKNOWN_AGENT),
            Err(other) => panic!("expected the typed RunError::Agent(Other(..)), got {other:?}"),
            Ok(_) => panic!("a failed run must never collect as Ok"),
        }
    }

    /// Shared body for T3–T5: the [`FailureSlot`] must stay EMPTY, so `collect()`
    /// returns `RunError::Other` carrying the frame text — the same as
    /// `TokioRunner` for an interrupt. The variant is pinned on purpose: a
    /// change to it must update these tests in the same PR.
    async fn assert_untyped_failure(input: fn() -> Input, prefix_len: usize, text: &str) {
        let (events, result) = input();
        let frames = frames(into_streaming(events, result)).await;
        assert_eq!(
            frames.len(),
            prefix_len + 1,
            "prefix plus one synthetic frame: {frames:?}"
        );
        if prefix_len == 1 {
            assert!(
                matches!(frames[0], AgentEvent::TurnStarted { turn: 0 }),
                "the input prefix must stay in place: {frames:?}"
            );
        }
        assert_one_terminal_last(&frames);
        match frames.last() {
            Some(AgentEvent::RunFailed { error }) => assert_eq!(error, text),
            other => panic!("the synthetic terminal must be RunFailed, got {other:?}"),
        }

        let (events, result) = input();
        match into_streaming(events, result).collect().await {
            Err(RunError::Other(e)) => assert_eq!(e.to_string(), text),
            Err(other) => {
                panic!("the slot must stay empty, so expected RunError::Other, got {other:?}")
            }
            Ok(_) => panic!("a failed run must never collect as Ok"),
        }
    }

    /// T3.
    #[tokio::test]
    async fn cancelled_run_collects_as_err_with_the_canonical_text() {
        assert_untyped_failure(|| interrupted(RunError::Cancelled), 1, "run cancelled").await;
    }

    /// T4.
    #[tokio::test]
    async fn timed_out_run_collects_as_err_with_the_canonical_text() {
        assert_untyped_failure(
            || interrupted(RunError::Timeout),
            1,
            RunInterrupt::TimedOut.terminal_message(),
        )
        .await;
    }

    /// T5.
    #[tokio::test]
    async fn infra_failure_collects_as_err_with_its_own_text() {
        assert_untyped_failure(infra_failure, 0, INFRA).await;
    }

    fn unknown_outcome() -> Input {
        let ids = RunIds {
            workflow_id: "w".to_owned(),
            run_id: Some("r".to_owned()),
        };
        let reason = OutcomeUnknownReason::LimitReached;
        let error = RunOutcomeUnknown::new(ids, reason, "boom".to_owned());
        (Vec::new(), Err(RunError::Other(anyhow::Error::new(error))))
    }

    #[tokio::test]
    async fn an_unknown_outcome_collects_the_typed_error() {
        let (events, result) = unknown_outcome();
        let error = match into_streaming(events, result).collect().await {
            Err(error) => error,
            Ok(_) => panic!("a failed run must never collect as Ok"),
        };
        assert!(matches!(error, RunError::Other(_)), "{error:?}");
        assert!(RunOutcomeUnknown::from_run_error(&error).is_some());
        assert!(!error.to_string().contains("agent failed"), "{error}");

        let (events, result) = unknown_outcome();
        let streaming = into_streaming(events, result);
        let error = match streaming.collect_typed::<String>().await {
            Err(error) => error,
            Ok(_) => panic!("a failed run must never collect as Ok"),
        };
        assert!(RunOutcomeUnknown::from_agent_error(&error).is_some());
    }

    /// T6.
    #[tokio::test]
    async fn successful_run_gains_no_frame_and_collects_ok() {
        let events = vec![
            AgentEvent::MessageOutput {
                item: Item::AssistantMessage {
                    content: vec![ContentPart::Text {
                        text: "hi".to_owned(),
                    }],
                    agent: None,
                },
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        let collected = into_streaming(events, Ok(RunResult::default()))
            .collect()
            .await
            .unwrap_or_else(|e| panic!("a completed run must collect as Ok, got {e:?}"));
        assert_eq!(collected.final_output, "hi");
        assert_eq!(
            collected.events.len(),
            2,
            "no frame appended: {:?}",
            collected.events
        );
        assert_one_terminal_last(&collected.events);
        assert!(matches!(
            collected.events[1],
            AgentEvent::RunCompleted { .. }
        ));
    }

    /// T7 — decided 2026-09-26: the event log wins. A log ending in
    /// `RunCompleted` gets no second terminal even when the result is `Err`, so
    /// `collect()` returns `Ok` while `run()` would return `Err`. `run()` and
    /// `collect()` differ in `Ok` versus `Err` only in this state. It is
    /// unreachable today: `DurableDriver::interrupt` returns a `Done` outcome
    /// unchanged, pinned by `driver.rs`'s `terminal_wins_over_late_interrupt`.
    #[tokio::test]
    async fn log_ending_in_run_completed_wins_over_an_err_result() {
        let events = vec![
            AgentEvent::TurnStarted { turn: 0 },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        let collected = into_streaming(events, Err(RunError::Cancelled))
            .collect()
            .await
            .unwrap_or_else(|e| panic!("the log's RunCompleted must win, got {e:?}"));
        assert_eq!(
            collected.events.len(),
            2,
            "no second terminal: {:?}",
            collected.events
        );
        assert_one_terminal_last(&collected.events);
        assert!(matches!(
            collected.events[1],
            AgentEvent::RunCompleted { .. }
        ));
    }

    fn text_part(text: &str) -> Vec<ContentPart> {
        vec![ContentPart::Text { text: text.into() }]
    }

    fn user_text(item: &Item) -> Option<&str> {
        match item {
            Item::UserMessage { content } => match content.as_slice() {
                [ContentPart::Text { text }] => Some(text.as_str()),
                _ => None,
            },
            _ => None,
        }
    }

    async fn session_after_one_turn() -> Arc<dyn Session> {
        let session: Arc<dyn Session> = Arc::new(MemorySession::new());
        session
            .append(&[
                SessionEvent::user_message(text_part("q")),
                SessionEvent::assistant_message(text_part("a"), "a"),
            ])
            .await
            .unwrap();
        session
    }

    #[tokio::test]
    async fn load_and_record_adds_continue_for_no_input() {
        let session = session_after_one_turn().await;
        let (merged, recorder) = load_and_record(&session, "a", AgentInput::new())
            .await
            .unwrap();
        assert_eq!(merged.messages.len(), 3);
        assert_eq!(
            user_text(merged.messages.last().unwrap()),
            Some("Continue.")
        );
        let events = recorder.lock().unwrap().drain();
        assert!(!events
            .iter()
            .any(|e| matches!(e, SessionEvent::UserMessage { .. })));
    }

    #[tokio::test]
    async fn load_and_record_adds_nothing_for_new_input() {
        let session = session_after_one_turn().await;
        let (merged, _recorder) = load_and_record(&session, "a", AgentInput::from_user_text("n"))
            .await
            .unwrap();
        assert_eq!(merged.messages.len(), 3);
        assert_eq!(user_text(merged.messages.last().unwrap()), Some("n"));
        assert!(!merged
            .messages
            .iter()
            .any(|m| user_text(m) == Some("Continue.")));
    }

    /// Tests with a real SDK client. A callback is the server.
    mod sdk {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use futures_util::stream::BoxStream;
        use prost::Message;
        use temporalio_client::callback_based::{CallbackBasedGrpcService, GrpcSuccessResponse};
        use temporalio_client::tonic::Status;
        use temporalio_client::{ClientOptions, Connection, ConnectionOptions};
        use temporalio_common::protos::temporal::api::common::v1::{Payload, Payloads};
        use temporalio_common::protos::temporal::api::history::v1::{
            history_event::Attributes, History, HistoryEvent,
            WorkflowExecutionCompletedEventAttributes,
        };
        use temporalio_common::protos::temporal::api::workflow::v1::WorkflowExecutionInfo;
        use temporalio_common::protos::temporal::api::workflowservice::v1::{
            DescribeWorkflowExecutionRequest, DescribeWorkflowExecutionResponse,
            GetWorkflowExecutionHistoryRequest, GetWorkflowExecutionHistoryResponse,
            StartWorkflowExecutionResponse,
        };

        use super::*;
        use crate::payloads::{FinalOutputPayload, RunStatusPayload};

        /// The reply to one request.
        type Reply = Result<Vec<u8>, Status>;

        /// A client whose server starts each workflow with the run id `run-1`.
        /// `wait` answers each request of a wait for the result, and `probe`
        /// answers each request of a probe.
        async fn client(
            wait: impl Fn(GetWorkflowExecutionHistoryRequest) -> Reply + Send + Sync + 'static,
            probe: impl Fn(DescribeWorkflowExecutionRequest) -> Reply + Send + Sync + 'static,
        ) -> Client {
            let service = CallbackBasedGrpcService {
                callback: Arc::new(move |request| {
                    let reply = match request.rpc.as_str() {
                        // An empty body is a valid default response.
                        "GetSystemInfo" => Ok(Vec::new()),
                        "StartWorkflowExecution" => Ok(StartWorkflowExecutionResponse {
                            run_id: "run-1".to_owned(),
                            ..Default::default()
                        }
                        .encode_to_vec()),
                        "GetWorkflowExecutionHistory" => wait(
                            GetWorkflowExecutionHistoryRequest::decode(request.proto)
                                .expect("a history request"),
                        ),
                        "DescribeWorkflowExecution" => probe(
                            DescribeWorkflowExecutionRequest::decode(request.proto)
                                .expect("a describe request"),
                        ),
                        _ => Err(Status::unavailable("no such call")),
                    };
                    Box::pin(async move {
                        reply.map(|proto| GrpcSuccessResponse {
                            headers: Default::default(),
                            proto,
                        })
                    })
                }),
            };
            let url = url::Url::parse("http://localhost:7233").unwrap();
            let options = ConnectionOptions::new(url)
                .service_override(service)
                .dns_load_balancing(None)
                .build();
            let connection = Connection::connect(options).await.unwrap();
            Client::new(connection, ClientOptions::new("ns").build()).unwrap()
        }

        /// The close event of a completed run with the output `done`.
        fn completed() -> Vec<u8> {
            let outcome = DurableRunOutcome {
                status: RunStatusPayload::Completed(FinalOutputPayload {
                    content: vec![ContentPart::Text {
                        text: "done".into(),
                    }],
                    usage: TokenUsage::default(),
                }),
                events: Vec::new(),
                usage: TokenUsage::default(),
            };
            let payload = Payload {
                metadata: [("encoding".to_owned(), b"json/plain".to_vec())].into(),
                data: serde_json::to_vec(&outcome).unwrap(),
                ..Default::default()
            };
            let attributes = WorkflowExecutionCompletedEventAttributes {
                result: Some(Payloads {
                    payloads: vec![payload],
                }),
                ..Default::default()
            };
            let event = HistoryEvent {
                attributes: Some(Attributes::WorkflowExecutionCompletedEventAttributes(
                    attributes,
                )),
                ..Default::default()
            };
            GetWorkflowExecutionHistoryResponse {
                history: Some(History {
                    events: vec![event],
                }),
                ..Default::default()
            }
            .encode_to_vec()
        }

        /// Only the name of the agent is used, because no worker runs.
        struct Named;

        #[async_trait]
        impl Agent<()> for Named {
            fn name(&self) -> &str {
                "a"
            }

            fn description(&self) -> &str {
                ""
            }

            async fn run(
                &self,
                _ctx: RunContext<()>,
                _input: AgentInput,
            ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
                unreachable!("the runner does not run the agent")
            }
        }

        async fn run(runner: &TemporalRunner) -> Result<RunResult, RunError> {
            let input = AgentInput::from_user_text("q");
            runner
                .run(&Named, test_ctx(), input, RunConfig::default())
                .await
        }

        async fn collect_stream(runner: &TemporalRunner) -> Result<RunResult, RunError> {
            let input = AgentInput::from_user_text("q");
            runner
                .run_streamed(&Named, test_ctx(), input, RunConfig::default())
                .await?
                .collect()
                .await
        }

        fn assert_limit_reached(result: Result<RunResult, RunError>) {
            let error = result.expect_err("the outcome is unknown");
            let unknown = RunOutcomeUnknown::from_run_error(&error).expect("the typed error");
            assert_eq!(unknown.reason(), OutcomeUnknownReason::LimitReached);
            assert_eq!(unknown.run_id(), Some("run-1"));
        }

        async fn started_run(client: Client) -> SdkRun {
            let runner = TemporalRunner::new(client, TemporalRunnerConfig::new("q"));
            let input = AgentInput::from_user_text("q");
            let prepared = runner
                .prepare(&Named, test_ctx(), input, RunConfig::default())
                .await
                .unwrap();
            runner.start(prepared.input, None).await.unwrap()
        }

        /// Probe one time. The server answers each describe request with `reply`.
        /// The value is the result of the probe and the requests.
        async fn probe_once(
            reply: Reply,
        ) -> (
            Result<(), WaitFailure>,
            RunIds,
            Vec<DescribeWorkflowExecutionRequest>,
        ) {
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = requests.clone();
            let client = client(
                |_| panic!("the probe sends no history request"),
                move |request| {
                    seen.lock().unwrap().push(request);
                    reply.clone()
                },
            )
            .await;
            let run = started_run(client).await;
            let result = run.probe().await;
            let requests = requests.lock().unwrap().clone();
            (result, run.ids(), requests)
        }

        #[tokio::test]
        async fn the_probe_sends_one_describe_request() {
            let (result, ids, requests) = probe_once(Ok(Vec::new())).await;

            result.expect("the probe succeeds");
            let [request] = requests.as_slice() else {
                panic!("one describe request: {requests:?}");
            };
            assert_eq!(request.namespace, "ns");
            let execution = request.execution.as_ref().expect("an execution");
            assert_eq!(execution.workflow_id, ids.workflow_id);
            assert_eq!(execution.run_id, "run-1");
        }

        #[tokio::test]
        async fn the_probe_uses_no_sdk_retries() {
            let (result, _, requests) = probe_once(Err(Status::unavailable("down"))).await;

            assert!(
                matches!(result, Err(WaitFailure::Transient(_))),
                "{result:?}"
            );
            assert_eq!(requests.len(), 1);
        }

        /// The SDK cannot decode a negative history length.
        #[tokio::test]
        async fn a_probe_reply_that_cannot_be_decoded_is_a_success() {
            let reply = DescribeWorkflowExecutionResponse {
                workflow_execution_info: Some(WorkflowExecutionInfo {
                    history_length: -1,
                    ..Default::default()
                }),
                ..Default::default()
            };

            let (result, _, requests) = probe_once(Ok(reply.encode_to_vec())).await;

            result.expect("the server answered");
            assert_eq!(requests.len(), 1);
        }

        /// The SDK pauses are long for `ResourceExhausted`. With its default
        /// retries, one wait is so long that it closes the outage.
        #[tokio::test]
        async fn refused_long_polls_reach_the_limit() {
            let client = client(
                |_| Err(Status::resource_exhausted("no long polls")),
                |_| Ok(Vec::new()),
            )
            .await;
            let config = TemporalRunnerConfig::new("q").with_outage_limit(Duration::from_secs(2));
            let runner = TemporalRunner::new(client, config);

            let result = tokio::time::timeout(Duration::from_secs(10), run(&runner))
                .await
                .expect("the limit ends the run");

            assert_limit_reached(result);
        }

        /// Four errors are more than the tries of a loop wait can hide. The
        /// default retries of the connection hide them.
        #[tokio::test]
        async fn limit_zero_keeps_the_sdk_retries() {
            let polls = Arc::new(AtomicUsize::new(0));
            let count = polls.clone();
            let client = client(
                move |_| match count.fetch_add(1, Ordering::SeqCst) {
                    0..4 => Err(Status::unavailable("try again")),
                    _ => Ok(completed()),
                },
                |_| panic!("limit zero sends no probe"),
            )
            .await;
            let config = TemporalRunnerConfig::new("q").with_outage_limit(Duration::ZERO);
            let runner = TemporalRunner::new(client, config);

            let result = run(&runner).await.expect("the run is Ok");

            assert_eq!(result.final_output, "done");
            assert_eq!(polls.load(Ordering::SeqCst), 5);
        }

        #[tokio::test]
        async fn the_limit_is_used_by_each_run_path() {
            let down = || Err(Status::unavailable("down"));
            let client = client(move |_| down(), move |_| down()).await;
            let config = TemporalRunnerConfig::new("q").with_outage_limit(Duration::from_secs(1));
            let live = TemporalRunner::new(client.clone(), config.clone());
            let buffered = TemporalRunner::new(client, config.without_live_events());
            let limit = Duration::from_secs(6);

            let (run, streamed, buffered) = tokio::join!(
                tokio::time::timeout(limit, run(&live)),
                tokio::time::timeout(limit, collect_stream(&live)),
                tokio::time::timeout(limit, collect_stream(&buffered)),
            );

            assert_limit_reached(run.expect("`run` uses the limit"));
            assert_limit_reached(streamed.expect("`run_streamed` uses the limit"));
            assert_limit_reached(buffered.expect("a buffered stream uses the limit"));
        }
    }
}
