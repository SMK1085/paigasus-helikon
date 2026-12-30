//! `paigasus-helikon-runtime-tokio` — the default ephemeral Tokio runner.
//!
//! [`TokioRunner`] implements [`paigasus_helikon_core::Runner`] by consuming
//! the agent's [`paigasus_helikon_core::AgentEvent`] stream and adding
//! run-level control (cancellation, timeout, aggregation) at the boundary. It
//! does not own the loop driver — the agent does (see ADR-13).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::stream::StreamExt as _;
use paigasus_helikon_core::{
    effective_interrupt, open_deferrals, seed_conversation, Agent, AgentEvent, AgentInput,
    CancellationToken, DeferralSlot, ResumePlan, RunConfig, RunContext, RunError, RunInterrupt,
    RunResult, RunResultStreaming, Runner, Session, SessionError, SessionRecorder,
    SessionWriteSlot, StopReason,
};

mod ready_now;
pub mod retry;
pub use retry::{RetryPolicy, RetryingModel};

use ready_now::ReadyNow;

/// Read handle for the interrupt committed by [`controlled`], if any.
struct InterruptHandle(Arc<Mutex<Option<RunInterrupt>>>);

impl InterruptHandle {
    fn get(&self) -> Option<RunInterrupt> {
        *self.0.lock().unwrap()
    }
}

/// The most events that the drain after a cancel or a deadline takes.
///
/// A branch marker counts only if the item before it was also a marker. So
/// the markers of a merge do not make the drain keep fewer other events, and a
/// stream of only markers still stops.
///
/// An agent that stays ready would otherwise keep the drain in its loop, and
/// the run would not end. The value is the same as the drain bound of the
/// `ParallelAgent` in `paigasus-helikon-core`.
const MAX_DRAIN_EVENTS: usize = 4096;

/// Wrap an agent event stream with cancel/deadline control.
///
/// Passes agent events through. `agent_cancel` is the agent's token, a child
/// of `caller_cancel`. On a cancel or at the deadline, this function commits
/// the reason into the returned handle. Then it yields the events that the
/// agent has ready at once, and ends the stream. Dropping the inner stream
/// cancels the nested awaits that are still in flight.
///
/// - At the deadline, it commits `TimedOut` and fires `agent_cancel`, so the
///   agent can flush. It never fires `caller_cancel`.
/// - When `agent_cancel` fires and it is not the deadline, it commits
///   `Cancelled` and fires `caller_cancel`. So an in-run cancel (a hook, a
///   permission policy, a turn checkpoint) reaches the caller's token, as
///   before the agent got a child token.
///
/// An event that is ready when the agent token fires still mirrors the cancel
/// to `caller_cancel` before it is yielded.
///
/// The interrupt, if any, is committed *before* the terminating `None`, so a
/// caller reading the handle after draining never sees a stale value. A run
/// that ends naturally commits nothing and the handle stays `None`. A stream
/// that ends after the agent token fired commits `Cancelled`. A terminal event
/// among the drained events wins over the interrupt in the caller
/// (`effective_interrupt`). The select polls the agent stream first, so a
/// stream that stays ready can delay the cancel or deadline branch. After the
/// runner takes that branch, the drain takes at most `MAX_DRAIN_EVENTS` events
/// and then ends the stream with the committed interrupt. A branch marker
/// counts only if the item before it was also a marker.
fn controlled(
    mut stream: BoxStream<'static, AgentEvent>,
    agent_cancel: CancellationToken,
    caller_cancel: CancellationToken,
    timeout: Option<Duration>,
) -> (BoxStream<'static, AgentEvent>, InterruptHandle) {
    let cell = Arc::new(Mutex::new(None));
    let handle = InterruptHandle(Arc::clone(&cell));
    let out = async_stream::stream! {
        let sleep = async move {
            match timeout {
                Some(d) => tokio::time::sleep(d).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(sleep);
        let mut drain = false;
        loop {
            tokio::select! {
                biased;
                maybe_ev = stream.next() => {
                    match maybe_ev {
                        Some(ev) => {
                            // The agent fired its own token, and this event
                            // was ready first. Mirror the cancel now: a
                            // consumer may stop at a terminal event. A
                            // timeout never gets here, because the sleep arm
                            // breaks out of the loop first.
                            if agent_cancel.is_cancelled() {
                                caller_cancel.cancel();
                            }
                            yield ev;
                        }
                        None => {
                            // The agent stream ended. If the token fired, the
                            // agent ended early because of the cancel (a model
                            // must not emit `Finish` on cancel), so record it.
                            // A real terminal event still wins in `run`.
                            if agent_cancel.is_cancelled() {
                                *cell.lock().unwrap() = Some(RunInterrupt::Cancelled);
                                caller_cancel.cancel();
                            }
                            break;
                        }
                    }
                }
                () = agent_cancel.cancelled() => {
                    *cell.lock().unwrap() = Some(RunInterrupt::Cancelled);
                    caller_cancel.cancel();
                    drain = true;
                    break;
                }
                () = &mut sleep => {
                    *cell.lock().unwrap() = Some(RunInterrupt::TimedOut);
                    agent_cancel.cancel();
                    drain = true;
                    break;
                }
            }
        }
        // Yield the events that the agent has ready at once after the cancel,
        // for example the flush of a `ParallelAgent`. Stop at the first poll
        // that is not ready: the stream is then dropped.
        // Take at most `MAX_DRAIN_EVENTS`, so an agent that stays ready cannot
        // keep this drain from its end. The committed interrupt stays. The
        // cap does not apply before the interrupt branch is taken.
        if drain {
            let mut drained = 0usize;
            let mut after_marker = false;
            while let ReadyNow::Item(ev) = ready_now::poll_ready_now(&mut stream) {
                let is_marker = matches!(ev, AgentEvent::BranchChanged { .. });
                let counts = !is_marker || after_marker;
                after_marker = is_marker;
                yield ev;
                drained += usize::from(counts);
                if drained >= MAX_DRAIN_EVENTS {
                    tracing::debug!(
                        target: "paigasus::runtime_tokio::runner",
                        drained,
                        "drain after a cancel or a deadline stopped at its bound"
                    );
                    break;
                }
            }
        }
    };
    (Box::pin(out), handle)
}

/// Race the session load against the run's cancel token.
///
/// A session read can hang. Without this race a cancel could not end the run
/// until the read returned, because `controlled` starts only after the load.
/// A cancel that wins drops the load future and gives `RunError::Cancelled`.
/// The load runs first when both are ready, so a finished load is not lost.
/// This is on purpose: a token that fired before the call, with a load that is
/// ready, still starts the run. The run then ends `Cancelled` and its
/// finalize step records the close-out of open deferrals on a resume (the
/// `prefired_cancel_on_*resume*` tests pin this). Only a cancel that fires
/// while the load is still pending, and wins the select, skips the run and
/// appends nothing. A cancel that races a load that becomes ready can still
/// start the run, and the run can append its input. After
/// `RunError::Cancelled`, a caller must not assume that no append happened.
async fn load_unless_cancelled(
    cancel: &CancellationToken,
    load: impl std::future::Future<Output = Result<Loaded, RunError>>,
) -> Result<Loaded, RunError> {
    tokio::select! {
        biased;
        loaded = load => loaded,
        () = cancel.cancelled() => Err(RunError::Cancelled),
    }
}

/// Await the agent's `run` future and mirror an in-run cancel at once.
///
/// While `start` is pending, a fire of `agent_cancel` fires `caller_cancel`
/// at once. Then this function awaits the same `start` future to its end. It
/// does not drop or restart it. So an agent that fires its token in `run`
/// and then waits, for example for its cleanup, does not keep the caller's
/// token live. No deadline runs here (the timer starts in `controlled`), so a
/// fired agent token is a cancel. A caller cancel also fires `agent_cancel`,
/// and the second cancel of the caller's token does nothing.
async fn start_mirroring_cancel<T>(
    start: impl std::future::Future<Output = T>,
    agent_cancel: &CancellationToken,
    caller_cancel: &CancellationToken,
) -> T {
    tokio::pin!(start);
    tokio::select! {
        biased;
        out = &mut start => return out,
        () = agent_cancel.cancelled() => caller_cancel.cancel(),
    }
    start.await
}

/// What [`load_and_record`] gives the run.
struct Loaded {
    /// The input for the agent.
    input: AgentInput,
    /// The recorder, seeded with the run's new input messages.
    recorder: Arc<Mutex<SessionRecorder>>,
    /// `true` when the run resumes deferred tool calls.
    resuming: bool,
}

/// Read the session, make the agent input, and seed a recorder with the run's
/// new input messages.
///
/// A read failure is a hard error: the run cannot faithfully resume from an
/// unreadable session, so it fails before the agent starts.
///
/// The run resumes when the input has resolutions or the log has open
/// deferrals. A resume gets a validated [`ResumePlan`]: the plan carries the
/// history, and the agent input carries only the new messages. An invalid
/// resume fails with `RunError::InvalidResume` before the agent starts, and
/// nothing is recorded. Other runs get the result of
/// [`seed_conversation`]. This is `history ++ input.messages`. When the input
/// has no turn item, and the history ends with an assistant message or holds
/// only `System` items, the result also ends with a "Continue." user message.
/// The session never stores that message.
///
/// The recorder always gets the run's deferral slot, so a stored
/// `ToolDeferred` event holds the raw arguments, not the redacted event copy.
async fn load_and_record(
    session: &Arc<dyn Session>,
    agent_name: &str,
    input: AgentInput,
    deferrals: DeferralSlot,
    max_agent_depth: u32,
) -> Result<Loaded, RunError> {
    let snapshot = session
        .snapshot()
        .await
        .map_err(|e| RunError::Other(anyhow::Error::new(e)))?;
    let events = session
        .events(None)
        .await
        .map_err(|e| RunError::Other(anyhow::Error::new(e)))?;
    let resuming = !input.resolutions().is_empty() || !open_deferrals(&events).is_empty();

    let mut recorder = SessionRecorder::new(agent_name).with_deferral_slot(deferrals);
    let mut agent_input = AgentInput::new();
    if resuming {
        let plan =
            ResumePlan::from_events(&events, &snapshot, agent_name, &input, max_agent_depth)?;
        recorder = recorder.with_resume_plan(&plan);
        recorder.record_input(&input.messages);
        agent_input.messages = input.messages;
        agent_input = agent_input.with_resume_plan(plan);
    } else {
        recorder.record_input(&input.messages);
        agent_input.messages = seed_conversation(snapshot.messages, input.messages);
    }
    Ok(Loaded {
        input: agent_input,
        recorder: Arc::new(Mutex::new(recorder)),
        resuming,
    })
}

/// Post-run finalization: drain the recorder and append the run's events.
///
/// An append error is logged and returned. The caller decides what it means:
/// a run that defers or resumes fails with it (the session lost the deferral
/// or the resumed results), and other runs ignore it (best-effort).
async fn finalize(
    session: &Arc<dyn Session>,
    recorder: &Arc<Mutex<SessionRecorder>>,
) -> Result<(), SessionError> {
    let events = recorder
        .lock()
        .expect("session recorder mutex poisoned")
        .drain();
    let result = session.append(&events).await;
    if let Err(e) = &result {
        tracing::warn!(
            target: "paigasus::runtime_tokio::runner",
            error = %e,
            "session persistence failed during finalize"
        );
    }
    result
}

/// Record a lost strict session write and make the `RunFailed` event that
/// replaces the run's terminal event.
fn lost_write(slot: &SessionWriteSlot, e: SessionError) -> AgentEvent {
    let error = format!("session write failed: {e}");
    slot.set(e);
    AgentEvent::RunFailed { error }
}

/// The default ephemeral execution backend. Stateless.
///
/// The runner gives the agent a child of the caller's cancellation token.
/// A timeout fires only the token of the agent, so models and tools see a
/// cancel at the deadline. The runner does not fire the caller's token for a
/// timeout. A cancel from inside the run, for example from a hook, still fires
/// the caller's token. After a cancel or at the deadline, the runner stores the
/// events that the agent yields with no wait. A terminal event among them wins
/// over the cancel or the timeout. After the runner takes the cancel or
/// deadline branch, it takes at most 4096 such events. A
/// [`AgentEvent::BranchChanged`] counts only if the event before it was also
/// one. A stream that stays ready can still delay that branch, as before.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioRunner;

#[async_trait]
impl<Ctx> Runner<Ctx> for TokioRunner
where
    Ctx: Send + Sync + 'static,
{
    /// Run the agent to its end and return the collected result.
    ///
    /// A timeout fires the token of the agent, which is a child of the token
    /// in `ctx`. It does not fire the caller's token. A cancel from inside the
    /// run still fires the caller's token. After a cancel or at the deadline,
    /// the runner stores the events that the agent yields with no wait, for
    /// example the flush of a `ParallelAgent`. A terminal event among them
    /// wins over the cancel or the timeout.
    async fn run(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        input: AgentInput,
        config: RunConfig,
    ) -> Result<RunResult, RunError> {
        let timeout = config.timeout;
        let max_agent_depth = config.max_agent_depth;
        let ctx = ctx.with_run_config(config);
        let cancel = ctx.cancel().clone();
        let agent_cancel = cancel.child_token();
        let session = ctx.session().clone();
        let failure = ctx.failure_handle();

        // Load persisted history (or the resume plan) and seed the recorder
        // with the new turn.
        let Loaded {
            input,
            recorder,
            resuming,
        } = load_unless_cancelled(
            &cancel,
            load_and_record(
                &session,
                agent.name(),
                input,
                ctx.deferral_handle(),
                max_agent_depth,
            ),
        )
        .await?;

        // The agent gets a child token. A timeout fires only the child, so the
        // agent can flush and the caller's token stays as it is. A cancel of
        // the caller's token reaches the child at once.
        let started = start_mirroring_cancel(
            agent.run(ctx.with_cancel(agent_cancel.clone()), input),
            &agent_cancel,
            &cancel,
        )
        .await;
        // `start_mirroring_cancel` lets a finished `run` win over the cancel.
        // So a cancel that the agent fired in a `run` that ended in the same
        // poll is mirrored here. No deadline can have fired yet, so a fired
        // agent token is a cancel. This also applies when `run` failed.
        if agent_cancel.is_cancelled() {
            cancel.cancel();
        }
        let stream = started?;
        let (controlled_stream, interrupt) = controlled(stream, agent_cancel, cancel, timeout);
        let rec_inspect = Arc::clone(&recorder);
        let recorded = controlled_stream
            .inspect(move |ev| {
                rec_inspect
                    .lock()
                    .expect("session recorder mutex poisoned")
                    .observe(ev)
            })
            .boxed();
        // Do NOT `?`-short-circuit before finalize: agent failures surface as
        // collect()=Err, and finalize must still run.
        let collected = RunResultStreaming::with_failure(recorded, failure)
            .collect()
            .await;
        let written = finalize(&session, &recorder).await;

        // A run that defers or resumes must not lose its write: the session
        // would lose the deferral, or the results of calls that may have run.
        // This error wins over the agent result and the interrupt.
        let deferred = matches!(
            &collected,
            Ok(r) if matches!(r.stop_reason, StopReason::Deferred { .. })
        );
        if let Err(e) = written {
            if resuming || deferred {
                return Err(RunError::SessionWrite(e));
            }
        }

        // A genuine terminal event (RunCompleted/RunFailed) is the run's true
        // outcome; a cancel/timeout overrides ONLY when no terminal was
        // observed — i.e. it actually aborted the run in-flight. The rule
        // itself lives in core as `effective_interrupt` so every runner applies
        // one definition (SMA-422); see `Runner::run`'s docs for the contract
        // and SMA-421 for the bug it closes.
        let saw_terminal = collected
            .as_ref()
            .map(|r| r.events.iter().any(AgentEvent::is_terminal))
            .unwrap_or(true); // Err(_) from collect() ⇔ a RunFailed was observed

        match effective_interrupt(interrupt.get(), saw_terminal).map(RunInterrupt::run_error) {
            Some(err) => Err(err),
            None => collected,
        }
    }

    /// Run the agent and return a streaming result handle.
    ///
    /// The cancel and timeout rules are the same as for `run`. The runner
    /// stores the events that the agent yields with no wait after a cancel or
    /// at the deadline, and a terminal event among them wins.
    async fn run_streamed(
        &self,
        agent: &(dyn Agent<Ctx> + '_),
        ctx: RunContext<Ctx>,
        input: AgentInput,
        config: RunConfig,
    ) -> Result<RunResultStreaming, RunError> {
        let timeout = config.timeout;
        let max_agent_depth = config.max_agent_depth;
        let ctx = ctx.with_run_config(config);
        let cancel = ctx.cancel().clone();
        let agent_cancel = cancel.child_token();
        let session = ctx.session().clone();
        let failure = ctx.failure_handle();

        let Loaded {
            input,
            recorder,
            resuming,
        } = load_unless_cancelled(
            &cancel,
            load_and_record(
                &session,
                agent.name(),
                input,
                ctx.deferral_handle(),
                max_agent_depth,
            ),
        )
        .await?;

        // The agent gets a child token. A timeout fires only the child, so the
        // agent can flush and the caller's token stays as it is. A cancel of
        // the caller's token reaches the child at once.
        let started = start_mirroring_cancel(
            agent.run(ctx.with_cancel(agent_cancel.clone()), input),
            &agent_cancel,
            &cancel,
        )
        .await;
        // `start_mirroring_cancel` lets a finished `run` win over the cancel.
        // So a cancel that the agent fired in a `run` that ended in the same
        // poll is mirrored here. No deadline can have fired yet, so a fired
        // agent token is a cancel. This also applies when `run` failed.
        if agent_cancel.is_cancelled() {
            cancel.cancel();
        }
        let stream = started?;
        let (controlled_stream, interrupt) = controlled(stream, agent_cancel, cancel, timeout);
        let rec_inspect = Arc::clone(&recorder);
        let mut recorded = controlled_stream
            .inspect(move |ev| {
                rec_inspect
                    .lock()
                    .expect("session recorder mutex poisoned")
                    .observe(ev)
            })
            .boxed();

        let slot = SessionWriteSlot::new();
        let write_slot = slot.clone();
        let out = async_stream::stream! {
            let mut saw_terminal = false;
            let mut finalized = false;
            while let Some(ev) = recorded.next().await {
                // Finalize BEFORE exposing a terminal event: a consumer may stop
                // polling (and drop the stream) the moment it sees the terminal,
                // so anything after the `yield` could never run.
                if AgentEvent::is_terminal(&ev) {
                    saw_terminal = true;
                    if !finalized {
                        finalized = true;
                        let written = finalize(&session, &recorder).await;
                        // A run that defers or resumes must not lose its
                        // write; it ends with RunFailed instead, and collect()
                        // returns RunError::SessionWrite from the slot.
                        let strict = resuming || matches!(ev, AgentEvent::RunDeferred { .. });
                        if let (Err(e), true) = (written, strict) {
                            yield lost_write(&write_slot, e);
                            continue;
                        }
                    }
                }
                yield ev;
            }
            // Synthesize a terminal ONLY when the run aborted in-flight (no real
            // terminal was ever yielded). Reaching here with `!saw_terminal`
            // means the loop never finalized, so finalize directly. A late
            // cancel/timeout that fired AFTER a real terminal — e.g. during a
            // suspending OnRunComplete hook — must NOT emit a second, synthetic
            // terminal; `effective_interrupt` is what decides that (SMA-422,
            // closing SMA-421). Note the natural-completion case (no terminal,
            // no interrupt) deliberately does not finalize here — pre-existing
            // behaviour, preserved.
            if let Some(i) = effective_interrupt(interrupt.get(), saw_terminal) {
                // A resuming run is strict here too: the approved tool may
                // have started. Other runs stay best-effort.
                match finalize(&session, &recorder).await {
                    Err(e) if resuming => yield lost_write(&write_slot, e),
                    _ => yield i.terminal_event(),
                }
            }
        };
        Ok(RunResultStreaming::with_failure(Box::pin(out), failure).with_session_write(slot))
    }
}
