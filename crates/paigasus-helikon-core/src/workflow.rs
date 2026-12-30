//! Deterministic workflow agents (SMA-325): [`SequentialAgent`],
//! [`ParallelAgent`], [`LoopAgent`].
//!
//! Each implements the same [`crate::Agent`] trait as `LlmAgent` and drives
//! sub-agents, merging their event streams with the handoff-driver convention:
//! swallow each child's `RunStarted`, fold `RunCompleted.usage` into a running
//! total, pass everything else through, and emit one outer `RunStarted` /
//! `RunCompleted`. Sub-agents coordinate through the run-scoped
//! [`crate::SessionState`]; each workflow agent auto-writes a child's final text
//! to `state[key]`.

use std::sync::Arc;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::future::Either;
use futures_util::stream::SelectAll;
use futures_util::StreamExt as _;
use tracing::Instrument as _;

use crate::branch_floor::BranchFloor;
use crate::branch_tags::BranchTags;
use crate::ready_now::{poll_ready_now, ReadyNow};
use crate::{
    Agent, AgentError, AgentEvent, AgentInput, CancellationToken, ContentPart, Item, RunConfig,
    RunContext, TokenUsage, TracerHandle,
};

/// Whether `input` carries resume data (resolutions or a resume plan).
///
/// Workflow agents cannot resume deferred calls and reject such input.
pub(crate) fn has_resume_input(input: &AgentInput) -> bool {
    !input.resolutions().is_empty() || input.resume_plan().is_some()
}

/// Concatenate the `ContentPart::Text` of an `Item::AssistantMessage`.
///
/// Returns `None` for a message that holds only provider data. It carries no
/// text, so it must not replace the text of an earlier message.
pub(crate) fn assistant_text(item: &Item) -> Option<String> {
    if item.is_provider_data_only() {
        return None;
    }
    match item {
        Item::AssistantMessage { content, .. } => Some(
            content
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(""),
        ),
        _ => None,
    }
}

/// The effective `max_agent_depth` for a (sub-)run.
pub(crate) fn max_depth(run_config: Option<&RunConfig>) -> u32 {
    run_config
        .map(|c| c.max_agent_depth)
        .unwrap_or_else(|| RunConfig::default().max_agent_depth)
}

/// Build the `invoke_agent` tracing span for a workflow agent's run, mirroring
/// the `LlmAgent` run span (operation, agent name, Langfuse trace attributes).
pub(crate) fn workflow_run_span(agent_name: &str, tracer: &TracerHandle) -> tracing::Span {
    let span = tracing::info_span!(
        target: "paigasus::core::workflow",
        "agent.run",
        otel.name = tracing::field::Empty,
        otel.kind = "internal",
        gen_ai.operation.name = "invoke_agent",
        gen_ai.agent.name = %agent_name,
        langfuse.session.id = tracing::field::Empty,
        langfuse.user.id = tracing::field::Empty,
        langfuse.trace.tags = tracing::field::Empty,
        gen_ai.usage.input_tokens = tracing::field::Empty,
        gen_ai.usage.output_tokens = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    );
    span.record("otel.name", format!("invoke_agent {agent_name}").as_str());
    if let Some(v) = tracer.session_id() {
        span.record("langfuse.session.id", v);
    }
    if let Some(v) = tracer.user_id() {
        span.record("langfuse.user.id", v);
    }
    if !tracer.tags().is_empty() {
        if let Ok(json) = serde_json::to_string(tracer.tags()) {
            span.record("langfuse.trace.tags", json.as_str());
        }
    }
    span
}

/// Runs sub-agents in order, threading the shared [`crate::SessionState`].
///
/// After each step completes, its final text is written to `state[key]` (key =
/// the agent's name, or an explicit key via [`SequentialAgent::then_keyed`]), so a
/// later step's dynamic `Instructions` closure can read it. Fail-fast on the first
/// step failure. The outer `RunCompleted` carries usage summed across all steps.
///
/// A cancel stops the next child from starting; the run then ends with no
/// terminal event.
/// After the last child's terminal event, the agent emits its own `RunCompleted`.
/// A cancel after that point does not change the result, because no check comes
/// before it.
pub struct SequentialAgent<Ctx> {
    name: String,
    description: String,
    agents: Vec<(String, Arc<dyn Agent<Ctx>>)>,
}

impl<Ctx> SequentialAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    /// Construct an empty sequence.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            agents: Vec::new(),
        }
    }

    /// Append a step keyed by the agent's own name.
    pub fn then(mut self, agent: impl Agent<Ctx> + 'static) -> Self {
        let key = agent.name().to_owned();
        self.agents.push((key, Arc::new(agent)));
        self
    }

    /// Append a step with an explicit state key (use when a name would collide).
    pub fn then_keyed(mut self, key: impl Into<String>, agent: impl Agent<Ctx> + 'static) -> Self {
        self.agents.push((key.into(), Arc::new(agent)));
        self
    }

    /// Append a pre-wrapped step keyed by the agent's name.
    pub fn then_shared(mut self, agent: Arc<dyn Agent<Ctx>>) -> Self {
        let key = agent.name().to_owned();
        self.agents.push((key, agent));
        self
    }
}

#[async_trait]
impl<Ctx> Agent<Ctx> for SequentialAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }

    async fn run(
        &self,
        ctx: RunContext<Ctx>,
        input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let name = self.name.clone();
        let agents = self.agents.clone();

        let stream = async_stream::stream! {
            let parent_failure = ctx.failure_handle();
            let span = workflow_run_span(&name, ctx.tracer());
            yield AgentEvent::RunStarted { agent: name.clone() };

            if crate::workflow::has_resume_input(&input) {
                parent_failure.set(AgentError::Other(anyhow::anyhow!(
                    "this agent cannot resume deferred calls"
                )));
                span.record("otel.status_code", "ERROR");
                yield AgentEvent::RunFailed {
                    error: "this agent cannot resume deferred calls".to_owned(),
                };
                return;
            }

            let max = max_depth(ctx.run_config());
            if ctx.agent_depth() + 1 > max {
                let err = AgentError::MaxAgentDepthExceeded { depth: ctx.agent_depth() + 1, max };
                let msg = err.to_string();
                parent_failure.set(err);
                span.record("otel.status_code", "ERROR");
                yield AgentEvent::RunFailed { error: msg };
                return;
            }

            let mut total = TokenUsage::default();
            for (key, agent) in &agents {
                // No child starts after a cancel. A consumer can cancel while
                // `AgentUpdated` is delivered, so check again before `run`.
                if ctx.cancel().is_cancelled() {
                    return;
                }
                let child = ctx.subagent_child();
                let failure = child.failure_handle();
                yield AgentEvent::AgentUpdated { agent: agent.name().to_owned() };
                if ctx.cancel().is_cancelled() {
                    return;
                }

                let mut sub = match agent.run(child, input.clone()).instrument(span.clone()).await {
                    Ok(s) => s,
                    Err(e) => {
                        let msg = e.to_string();
                        parent_failure.set(e);
                        span.record("otel.status_code", "ERROR");
                        yield AgentEvent::RunFailed { error: msg };
                        return;
                    }
                };

                let mut last_text = String::new();
                let mut failed = false;
                let mut saw_terminal = false;
                while let Some(ev) = sub.next().instrument(span.clone()).await {
                    saw_terminal |= ev.is_terminal();
                    match ev {
                        AgentEvent::RunStarted { .. } => {}
                        AgentEvent::RunCompleted { usage } => total.add(usage),
                        AgentEvent::RunFailed { error } => {
                            failed = true;
                            span.record("otel.status_code", "ERROR");
                            yield AgentEvent::RunFailed { error };
                        }
                        AgentEvent::MessageOutput { item } => {
                            if let Some(t) = assistant_text(&item) {
                                last_text = t;
                            }
                            yield AgentEvent::MessageOutput { item };
                        }
                        other => yield other,
                    }
                }

                // Fire OnSubagentStop after this child's stream fully drains.
                for hook in ctx.hooks().iter() {
                    let _ = hook
                        .on_event(&ctx, &crate::HookEvent::OnSubagentStop {
                            agent: agent.name().to_owned(),
                        })
                        .await;
                }

                // Same rule as `AgentAsTool`: a cancelled child with no terminal
                // event ends this run with no terminal event too.
                if !saw_terminal && ctx.cancel().is_cancelled() {
                    return;
                }

                if failed {
                    if let Some(e) = failure.take() {
                        parent_failure.set(e);
                    }
                    return;
                }
                ctx.state().set(key.clone(), last_text);
            }

            span.record("gen_ai.usage.input_tokens", total.input_tokens as i64);
            span.record("gen_ai.usage.output_tokens", total.output_tokens as i64);
            yield AgentEvent::RunCompleted { usage: total };
        };

        Ok(Box::pin(stream))
    }
}

/// Runs sub-agents concurrently (cooperative `futures::stream::select_all` — core
/// has no tokio runtime). Each branch is keyed; on completion its final text is
/// written to `state[key]` (disjoint keys → safe).
///
/// `final_output` is deterministic: a synthesized terminal `MessageOutput` carrying
/// a sorted-key JSON object `{key: branch_output}` is emitted before the outer
/// `RunCompleted`. Per-branch results are addressed individually via `state[key]`.
/// Failure is **collect-all**: child `RunFailed` events are swallowed, siblings
/// finish, and one aggregate `RunFailed` is emitted.
///
/// Cooperative concurrency suits IO-bound `model.invoke`; a CPU-bound branch would
/// starve siblings between `.await` points. This is not OS-thread parallelism.
///
/// **Event order.** The branches run at the same time, but their events do not
/// interleave inside a model response. One branch at a time holds the floor. A
/// branch takes the floor with the first event of a model response. It keeps
/// the floor until the last result of the tool calls of that response. The
/// events of the other branches wait in a queue, token deltas included. They
/// come out when the floor is free. So the live output of a branch can wait
/// while another branch holds the floor. After a cancel, the waiting deltas do
/// not come out.
///
/// A nested `ParallelAgent` can hold the floor of the outer agent for longer.
/// It swallows the `RunCompleted` of an inner branch that ends with text only.
/// The outer floor then stays held until the inner agent yields its next event.
/// Outside a response, the deltas of two branches can still interleave. The
/// agent does not promise one block of
/// events for each branch. The events of a branch that come out keep the order
/// of that branch.
///
/// **Source of an event.** Each event of a branch has a path that starts with
/// the key of the branch. The agent yields [`AgentEvent::BranchChanged`] directly
/// before an event whose path differs from the path of the event before it. A
/// [`crate::BranchTracker`] folds these markers into the path of each event. A
/// branch that is itself a `ParallelAgent` or a `GraphAgent` adds its own path
/// elements after the key. The `AgentUpdated` of a branch has the path of that
/// branch. The aggregate output, `RunCompleted` and `RunFailed` are from the
/// agent itself and have the empty path. A run that a cancel cuts can end at
/// the path of a branch. The markers make the branch keys visible to each
/// consumer of the stream.
///
/// **Bookkeeping on arrival.** The agent writes `state[key]` and calls the
/// `OnSubagentStop` hook when the branch ends, not when its events reach the
/// consumer. For a branch that waits in the queue, this can come before its
/// events. `RunResult.last_call_usage` follows the order of the yielded events.
/// It can name the last call of a different branch than before.
///
/// A waiting branch keeps running. Its tools and handoffs can run before its
/// events reach the consumer. The branch can even end before then. A cancel
/// when such an event arrives does not stop the tools of that branch. A host
/// that must stop a tool call uses a `PreToolUse` hook or a permission rule,
/// not the event stream.
///
/// The queue has no size limit. A waiting branch can do its full run while
/// another branch holds the floor. All its events then wait in memory, token
/// deltas included.
///
/// **Synthetic results.** A branch can end with a tool call that has no
/// result. The agent then yields a synthetic `ToolOutputItem` with the cancel
/// text for each open call, directly after the events of the branch. This also
/// happens with no cancel. Examples are an `OnHandoff` deny,
/// `MaxHandoffsExceeded`, the depth limit and an unknown handoff target.
/// Before, this text was only in the stored log.
///
/// **Stream polling.** All branches run in the one task that polls the stream
/// of the `ParallelAgent`. A host must not make the progress of a tool wait
/// for a stream event of a sibling branch. After 64 events in a row with no
/// output, the agent gives control back to the executor once. Then it checks
/// the cancel token.
///
/// **Cancel.** A cancel during the start of the branches stops the next branch
/// from starting. There is nothing to flush then. A cancel while the agent
/// merges the branch events flushes the queued events of the other branches. The
/// agent also closes each open round with synthetic results. Then it ends with
/// no terminal event. The flush takes at most 4096 more events from the
/// branch streams. A marker of a nested agent counts only if it comes directly
/// after another marker of the same branch. If every branch already ended
/// during the flush, the agent ends by the same rule as with no cancel. A
/// branch with no terminal event then ends the agent with no terminal event. A
/// failed branch gives the aggregate `RunFailed`. Else the agent yields the
/// aggregate output and `RunCompleted`.
///
/// After a cancel, the stream holds no `TokenDelta`, `ReasoningDelta` or
/// `ToolCallDelta`, also not for the branch that holds the floor. A finished
/// message holds the same text. If a response did not finish, its text that did
/// not come out before the cancel is lost. `TokioRunner` can lose the events of
/// this flush after the first 4096. A run that ends with `RunCompleted` after a
/// cancel can also miss deltas.
///
/// A cancel can skip `OnSubagentStop`. The hook that the cancel interrupts is
/// not called again. A hook that had not started fires after the flush, if the
/// host still polls the stream.
///
/// After the last branch's terminal event, the agent emits its own `RunCompleted`.
/// A cancel after that point does not change the result, because no check comes
/// before it.
pub struct ParallelAgent<Ctx> {
    name: String,
    description: String,
    branches: Vec<(String, Arc<dyn Agent<Ctx>>)>,
}

impl<Ctx> ParallelAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    /// Construct an empty parallel block.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            branches: Vec::new(),
        }
    }

    /// Add a branch keyed by the agent's own name.
    #[allow(clippy::should_implement_trait)]
    pub fn add(mut self, agent: impl Agent<Ctx> + 'static) -> Self {
        let key = agent.name().to_owned();
        self.branches.push((key, Arc::new(agent)));
        self
    }

    /// Add a branch with an explicit state key.
    pub fn branch(mut self, key: impl Into<String>, agent: impl Agent<Ctx> + 'static) -> Self {
        self.branches.push((key.into(), Arc::new(agent)));
        self
    }

    /// Add a pre-wrapped branch keyed by the agent's name.
    pub fn add_shared(mut self, agent: Arc<dyn Agent<Ctx>>) -> Self {
        let key = agent.name().to_owned();
        self.branches.push((key, agent));
        self
    }
}

/// The most events in a row that a merge loop takes with no output before it
/// gives control back to the executor once. The loops merge the streams of
/// `ParallelAgent` branches or of `GraphAgent` nodes.
///
/// A queued event gives no output. While one branch holds the floor and
/// another branch stays ready, the loop could otherwise run for ever in one
/// poll: the consumer gets no control, and the loop does not see a cancel.
pub(crate) const MAX_QUIET_EVENTS: usize = 64;

/// The most events that the cancel drain of a merge loop takes. The loops
/// merge the streams of `ParallelAgent` branches or of `GraphAgent` nodes.
///
/// A branch that stays ready would otherwise keep the drain in its loop. At
/// the bound the drain stops, as if no event were ready. The floor then
/// closes the open rounds with synthetic results. The events that the branch
/// streams did not give yet are not taken.
///
/// A nested agent can send a marker before each of its events. Such a marker
/// does not count, so the drain takes as many other events as without markers.
const MAX_DRAIN_EVENTS: usize = 4096;

/// A future that returns `Pending` once, with a wake, and then `Ready`.
///
/// It gives control back to the executor with no runtime dependency.
#[derive(Default)]
pub(crate) struct YieldOnce(bool);

impl std::future::Future for YieldOnce {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            std::task::Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

/// Fire `OnSubagentStop` for `agent`. Each hook call races `cancel`, and the
/// hook is polled first. Gives `Some(h + 1)` if the token won at hook `h`:
/// the index of the first hook that did not start.
pub(crate) async fn fire_stop_hooks<Ctx, C>(
    ctx: &RunContext<Ctx>,
    agent: &str,
    mut cancel: std::pin::Pin<&mut C>,
) -> Option<usize>
where
    Ctx: Send + Sync + 'static,
    C: std::future::Future<Output = ()>,
{
    let event = crate::HookEvent::OnSubagentStop {
        agent: agent.to_owned(),
    };
    for (h, hook) in ctx.hooks().iter().enumerate() {
        let fired = futures_util::future::select(hook.on_event(ctx, &event), cancel.as_mut()).await;
        if let Either::Right(((), _)) = fired {
            return Some(h + 1);
        }
    }
    None
}

/// Fire `OnSubagentStop` for `agent` from hook index `from`, with no race.
pub(crate) async fn fire_stop_hooks_from<Ctx>(ctx: &RunContext<Ctx>, agent: &str, from: usize)
where
    Ctx: Send + Sync + 'static,
{
    let event = crate::HookEvent::OnSubagentStop {
        agent: agent.to_owned(),
    };
    for hook in ctx.hooks().iter().skip(from) {
        let _ = hook.on_event(ctx, &event).await;
    }
}

/// Give the events that `merged` has ready at once to `floor`, at most
/// `MAX_DRAIN_EVENTS`. A marker counts only if the item before it from the same
/// branch was also a marker. `on_item` does the bookkeeping before the floor
/// takes the item; `None` is the end of a branch. `true` if `merged` ended.
///
/// The drain polls each stream of `merged` at least once, also a stream that
/// has no wake.
pub(crate) fn drain_ready<S>(
    span: &tracing::Span,
    merged: &mut SelectAll<S>,
    floor: &mut BranchFloor,
    out: &mut Vec<(usize, AgentEvent)>,
    mut on_item: impl FnMut(usize, Option<&AgentEvent>),
) -> bool
where
    S: futures_core::Stream<Item = (usize, Option<AgentEvent>)> + Unpin,
{
    // The drain polls the branch streams with no await, so the span guard
    // does not cross an await. Branch spans and logs of the drain keep this
    // span as their parent.
    let _g = span.enter();
    // `SelectAll` polls only the streams that got a wake. A cancel from another
    // thread sets the token first and sends the wakes later. So a nested agent
    // can have no wake here, but finished events in its queue. A new
    // `SelectAll` polls each of its streams once. An ended stream is not in the
    // old set, so no stream gets a poll after its end.
    *merged = std::mem::take(merged).into_iter().collect();
    let mut drained = 0usize;
    // The branches whose last item was a marker. This is for each branch,
    // because `SelectAll` alternates its streams: the markers of two branches
    // can come one after the other.
    let mut after_marker = std::collections::BTreeSet::new();
    loop {
        if drained >= MAX_DRAIN_EVENTS {
            // A branch that stays ready: stop as if no event were ready.
            tracing::debug!(
                target: "paigasus::core::workflow",
                drained,
                "cancel drain stopped at its bound"
            );
            return false;
        }
        match poll_ready_now(merged) {
            ReadyNow::Item((i, item)) => {
                let is_marker = matches!(item, Some(AgentEvent::BranchChanged { .. }));
                let counts = if is_marker {
                    // `false` if the branch was in the set.
                    !after_marker.insert(i)
                } else {
                    after_marker.remove(&i);
                    true
                };
                drained += usize::from(counts);
                on_item(i, item.as_ref());
                match item {
                    None => floor.end(i, out),
                    Some(ev) => floor.offer(i, ev, out),
                }
            }
            ReadyNow::Ended => return true,
            ReadyNow::NotReady => return false,
        }
    }
}

/// `false` for a delta after a cancel. Check this for each event, because the
/// token can fire while an agent yields a large queue. `ParallelAgent` and
/// `GraphAgent` use this rule.
///
/// A runner and an outer agent take a bounded number of events after a cancel.
/// The log does not store deltas, so they must not take the place of the
/// finished rounds.
pub(crate) fn may_yield(cancel: &CancellationToken, ev: &AgentEvent) -> bool {
    let is_delta = matches!(
        ev,
        AgentEvent::TokenDelta { .. }
            | AgentEvent::ReasoningDelta { .. }
            | AgentEvent::ToolCallDelta { .. }
    );
    !(is_delta && cancel.is_cancelled())
}

/// The bookkeeping of the `ParallelAgent` merge loop. It happens when an event
/// arrives, before the floor decides when the event is yielded.
struct MergeBook {
    total: TokenUsage,
    finals: Vec<String>,
    completed: std::collections::BTreeMap<String, String>,
    saw_failure: bool,
    terminal_seen: Vec<bool>,
}

impl MergeBook {
    fn new(branches: usize) -> Self {
        Self {
            total: TokenUsage::default(),
            finals: vec![String::new(); branches],
            completed: std::collections::BTreeMap::new(),
            saw_failure: false,
            terminal_seen: vec![false; branches],
        }
    }

    /// Record the event `ev` of branch `i` (state key `key`). Returns `true`
    /// if the branch ended (`RunCompleted` or `RunFailed`), so that its
    /// `OnSubagentStop` hooks must fire.
    fn record(
        &mut self,
        i: usize,
        key: &str,
        state: &crate::SessionState,
        ev: &AgentEvent,
    ) -> bool {
        self.terminal_seen[i] |= ev.is_terminal();
        match ev {
            AgentEvent::RunCompleted { usage } => {
                self.total.add(*usage);
                state.set(key.to_owned(), self.finals[i].clone());
                self.completed
                    .insert(key.to_owned(), self.finals[i].clone());
                // Each branch emits exactly one RunCompleted.
                true
            }
            AgentEvent::RunFailed { .. } => {
                // A failed branch's sub-run is still complete; report it.
                self.saw_failure = true;
                true
            }
            AgentEvent::MessageOutput { item } => {
                if let Some(t) = assistant_text(item) {
                    self.finals[i] = t;
                }
                false
            }
            _ => false,
        }
    }
}

#[async_trait]
impl<Ctx> Agent<Ctx> for ParallelAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }

    async fn run(
        &self,
        ctx: RunContext<Ctx>,
        input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let name = self.name.clone();
        let branches = self.branches.clone();

        let stream = async_stream::stream! {
            let parent_failure = ctx.failure_handle();
            let span = workflow_run_span(&name, ctx.tracer());
            yield AgentEvent::RunStarted { agent: name.clone() };

            if crate::workflow::has_resume_input(&input) {
                parent_failure.set(AgentError::Other(anyhow::anyhow!(
                    "this agent cannot resume deferred calls"
                )));
                span.record("otel.status_code", "ERROR");
                yield AgentEvent::RunFailed {
                    error: "this agent cannot resume deferred calls".to_owned(),
                };
                return;
            }

            let max = max_depth(ctx.run_config());
            if ctx.agent_depth() + 1 > max {
                let err = AgentError::MaxAgentDepthExceeded { depth: ctx.agent_depth() + 1, max };
                let msg = err.to_string();
                parent_failure.set(err);
                span.record("otel.status_code", "ERROR");
                yield AgentEvent::RunFailed { error: msg };
                return;
            }

            // Start every branch; tag its stream with the branch index. The
            // `(i, None)` item after the last event is the end marker of branch `i`.
            let mut tagged: Vec<BoxStream<'static, (usize, Option<AgentEvent>)>> = Vec::new();
            let mut failures: Vec<crate::FailureSlot> = Vec::new();
            // Branch keys must be unique: parallel branches write concurrently, so
            // a duplicate key would be clobbered by completion order (nondeterministic).
            // Fail fast before starting any branch, mirroring the handoff tool-name
            // collision guard in the LlmAgent driver.
            let mut seen_keys = std::collections::HashSet::new();
            for (key, _) in &branches {
                if !seen_keys.insert(key.clone()) {
                    let err = AgentError::Other(anyhow::anyhow!(
                        "duplicate parallel branch key: {key}"
                    ));
                    let msg = err.to_string();
                    parent_failure.set(err);
                    span.record("otel.status_code", "ERROR");
                    yield AgentEvent::RunFailed { error: msg };
                    return;
                }
            }
            let mut tags = BranchTags::new(branches.iter().map(|(key, _)| key.clone()).collect());
            for (i, (_, agent)) in branches.iter().enumerate() {
                // No branch starts after a cancel. A consumer can cancel while
                // `AgentUpdated` is delivered, so check again before `run`.
                if ctx.cancel().is_cancelled() {
                    return;
                }
                let child = ctx.subagent_child();
                failures.push(child.failure_handle());
                if let Some(marker) = tags.mark(Some(i)) {
                    yield marker;
                }
                yield AgentEvent::AgentUpdated { agent: agent.name().to_owned() };
                if ctx.cancel().is_cancelled() {
                    return;
                }
                match agent.run(child, input.clone()).instrument(span.clone()).await {
                    Ok(s) => tagged.push(Box::pin(
                        s.map(move |ev| (i, Some(ev))).chain(futures_util::stream::once(
                            futures_util::future::ready((i, None)),
                        )),
                    )),
                    Err(e) => {
                        let msg = e.to_string();
                        parent_failure.set(e);
                        span.record("otel.status_code", "ERROR");
                        if let Some(marker) = tags.mark(None) {
                            yield marker;
                        }
                        yield AgentEvent::RunFailed { error: msg };
                        return;
                    }
                }
            }

            let mut merged = futures_util::stream::select_all(tagged);
            let mut book = MergeBook::new(branches.len());
            // The floor keeps each tool round of a branch together in the
            // output. The bookkeeping happens on arrival; the floor only
            // decides when an event is yielded.
            let mut floor = BranchFloor::new(branches.len());
            let mut out: Vec<(usize, AgentEvent)> = Vec::new();

            // The merge loop also waits on the cancel token. Once this future
            // returned `Ready`, it is not polled again.
            let cancel_fut = ctx.cancel().clone().cancelled_owned();
            let mut cancel_fut = std::pin::pin!(cancel_fut);
            let mut cancelled = false;
            // The `OnSubagentStop` hooks that a cancel skipped:
            // (branch index, index of the first hook still to fire). The hook
            // whose await lost the race to the cancel is not called again: its
            // call was dropped, and a cancel can skip `OnSubagentStop`. Only
            // the hooks that did not start yet fire after the flush.
            let mut pending_stops: Vec<(usize, usize)> = Vec::new();
            // The events in a row that gave no output.
            let mut quiet = 0usize;

            loop {
                // `merged` is polled first: an event that is ready wins over
                // the cancel.
                let next = match futures_util::future::select(
                    merged.next().instrument(span.clone()),
                    cancel_fut.as_mut(),
                )
                .await
                {
                    Either::Left((next, _)) => next,
                    Either::Right(((), _)) => {
                        cancelled = true;
                        break;
                    }
                };
                let Some((i, item)) = next else { break };
                match item {
                    None => floor.end(i, &mut out),
                    Some(ev) => {
                        if book.record(i, &branches[i].0, ctx.state(), &ev) {
                            // A branch ended (`RunCompleted` or `RunFailed`): fire
                            // `OnSubagentStop` for its sub-agent. Each hook races the
                            // cancel token, so a slow hook cannot hold the queue.
                            if let Some(from) =
                                fire_stop_hooks(&ctx, branches[i].1.name(), cancel_fut.as_mut())
                                    .await
                            {
                                // Skip the interrupted hook; fire the hooks after it.
                                pending_stops.push((i, from));
                                cancelled = true;
                            }
                        }
                        floor.offer(i, ev, &mut out);
                    }
                }
                // A skipped delta gives no output, so it does not reset `quiet`.
                // Neither does a marker with no event after it.
                quiet += 1;
                for (i, e) in out.drain(..) {
                    let Some(e) = tags.take(i, e) else { continue };
                    if !may_yield(ctx.cancel(), &e) {
                        continue;
                    }
                    if let Some(marker) = tags.mark(Some(i)) {
                        yield marker;
                        // The consumer can fire the token while it gets the
                        // marker, and no delta comes after a cancel.
                        if !may_yield(ctx.cancel(), &e) {
                            continue;
                        }
                    }
                    quiet = 0;
                    yield e;
                }
                if cancelled {
                    break;
                }
                if quiet >= MAX_QUIET_EVENTS {
                    // A branch that stays ready can fill the queue with no
                    // output and no `Pending`. Give control back to the
                    // executor once, then look at the token: `cancel_fut` is
                    // not polled while `merged` stays ready.
                    quiet = 0;
                    YieldOnce::default().await;
                    if ctx.cancel().is_cancelled() {
                        cancelled = true;
                        break;
                    }
                }
            }

            if cancelled {
                // Take the events that are ready at once, with the bookkeeping
                // that needs no wait. The hooks of branches that end here fire
                // after the flush.
                let ended = drain_ready(&span, &mut merged, &mut floor, &mut out, |i, ev| {
                    if let Some(ev) = ev {
                        if book.record(i, &branches[i].0, ctx.state(), ev) {
                            pending_stops.push((i, 0));
                        }
                    }
                });
                if !ended {
                    // Close the open rounds with synthetic results and release
                    // the queue.
                    floor.cancel(&mut out);
                }
                // The events are yielded with no wait between them, so a runner
                // that polls this stream first gets them before it drops the
                // stream. But a runner takes a bounded number of events.
                // `may_yield` skips the deltas, so that they do not take the
                // place of finished rounds.
                for (i, e) in out.drain(..) {
                    let Some(e) = tags.take(i, e) else { continue };
                    if !may_yield(ctx.cancel(), &e) {
                        continue;
                    }
                    if let Some(marker) = tags.mark(Some(i)) {
                        yield marker;
                        // The same second check as in the merge loop.
                        if !may_yield(ctx.cancel(), &e) {
                            continue;
                        }
                    }
                    yield e;
                }
                // Best-effort: a runner can drop the stream while a hook waits.
                for (b, from) in std::mem::take(&mut pending_stops) {
                    fire_stop_hooks_from(&ctx, branches[b].1.name(), from).await;
                }
                if !ended {
                    return;
                }
                // Each branch ended: leave through the normal end below.
            }
            debug_assert!(floor.is_idle(), "the parallel floor is empty at the end of the merge");
            let MergeBook {
                total,
                completed,
                saw_failure,
                terminal_seen,
                ..
            } = book;

            // Same rule as `AgentAsTool`: a cancelled branch with no terminal
            // event ends this run with no terminal event too.
            if ctx.cancel().is_cancelled() && terminal_seen.iter().any(|t| !t) {
                return;
            }

            let mut first_err: Option<AgentError> = None;
            for fh in &failures {
                if let Some(e) = fh.take() {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
            if saw_failure || first_err.is_some() {
                let err = first_err
                    .unwrap_or_else(|| AgentError::Other(anyhow::anyhow!("a parallel branch failed")));
                let msg = err.to_string();
                parent_failure.set(err);
                span.record("otel.status_code", "ERROR");
                if let Some(marker) = tags.mark(None) {
                    yield marker;
                }
                yield AgentEvent::RunFailed { error: msg };
                return;
            }

            let json = serde_json::to_string(&completed).unwrap_or_else(|_| "{}".to_owned());
            if let Some(marker) = tags.mark(None) {
                yield marker;
            }
            // `RunCompleted` follows with the same path, so it needs no marker.
            yield AgentEvent::MessageOutput {
                item: Item::AssistantMessage {
                    content: vec![ContentPart::Text { text: json }],
                    agent: Some(name.clone()),
                },
            };
            span.record("gen_ai.usage.input_tokens", total.input_tokens as i64);
            span.record("gen_ai.usage.output_tokens", total.output_tokens as i64);
            yield AgentEvent::RunCompleted { usage: total };
        };

        Ok(Box::pin(stream))
    }
}

/// Repeats sub-agents (in order) up to `max_iterations`. After each sub-agent
/// completes, its final text is written to `state[key]` and its
/// [`crate::ActionsHandle`] is checked: if a tool escalated, the loop emits
/// `RunCompleted` and stops (success). Exhausting `max_iterations` without an
/// escalate emits `RunFailed` with [`AgentError::MaxIterationsExceeded`].
///
/// Escalate means "no more iterations," not "stop the current sub-agent now" —
/// the active sub-agent always finishes its run first. The signal is checked
/// after **each** sub-agent, so in a multi-sub-agent loop a mid-pass escalate
/// stops before the remaining sub-agents of that pass run.
///
/// A cancel stops the next child from starting; the run then ends with no
/// terminal event.
/// After the last child's terminal event, the agent emits its own terminal event.
/// This is `RunCompleted` after an escalate, or `RunFailed` with
/// `MaxIterationsExceeded` when the iterations end. A cancel after that point does
/// not change the result, because no check comes before it.
pub struct LoopAgent<Ctx> {
    name: String,
    description: String,
    agents: Vec<(String, Arc<dyn Agent<Ctx>>)>,
    max_iterations: u32,
}

impl<Ctx> LoopAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    /// Construct an empty loop with the given iteration budget.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        max_iterations: u32,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            agents: Vec::new(),
            max_iterations,
        }
    }

    /// Append a sub-agent keyed by its own name.
    pub fn then(mut self, agent: impl Agent<Ctx> + 'static) -> Self {
        let key = agent.name().to_owned();
        self.agents.push((key, Arc::new(agent)));
        self
    }

    /// Append a sub-agent with an explicit state key.
    pub fn then_keyed(mut self, key: impl Into<String>, agent: impl Agent<Ctx> + 'static) -> Self {
        self.agents.push((key.into(), Arc::new(agent)));
        self
    }

    /// Append a pre-wrapped sub-agent keyed by its name.
    pub fn then_shared(mut self, agent: Arc<dyn Agent<Ctx>>) -> Self {
        let key = agent.name().to_owned();
        self.agents.push((key, agent));
        self
    }
}

#[async_trait]
impl<Ctx> Agent<Ctx> for LoopAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }

    async fn run(
        &self,
        ctx: RunContext<Ctx>,
        input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let name = self.name.clone();
        let agents = self.agents.clone();
        let max_iterations = self.max_iterations;

        let stream = async_stream::stream! {
            let parent_failure = ctx.failure_handle();
            let span = workflow_run_span(&name, ctx.tracer());
            yield AgentEvent::RunStarted { agent: name.clone() };

            if crate::workflow::has_resume_input(&input) {
                parent_failure.set(AgentError::Other(anyhow::anyhow!(
                    "this agent cannot resume deferred calls"
                )));
                span.record("otel.status_code", "ERROR");
                yield AgentEvent::RunFailed {
                    error: "this agent cannot resume deferred calls".to_owned(),
                };
                return;
            }

            let max = max_depth(ctx.run_config());
            if ctx.agent_depth() + 1 > max {
                let err = AgentError::MaxAgentDepthExceeded { depth: ctx.agent_depth() + 1, max };
                let msg = err.to_string();
                parent_failure.set(err);
                span.record("otel.status_code", "ERROR");
                yield AgentEvent::RunFailed { error: msg };
                return;
            }

            let mut total = TokenUsage::default();
            for _iteration in 0..max_iterations {
                for (key, agent) in &agents {
                    // No child starts after a cancel. A consumer can cancel while
                    // `AgentUpdated` is delivered, so check again before `run`.
                    if ctx.cancel().is_cancelled() {
                        return;
                    }
                    let child = ctx.subagent_child();
                    let actions = child.actions().clone();
                    let failure = child.failure_handle();
                    yield AgentEvent::AgentUpdated { agent: agent.name().to_owned() };
                    if ctx.cancel().is_cancelled() {
                        return;
                    }

                    let mut sub = match agent.run(child, input.clone()).instrument(span.clone()).await {
                        Ok(s) => s,
                        Err(e) => {
                            let msg = e.to_string();
                            parent_failure.set(e);
                            span.record("otel.status_code", "ERROR");
                            yield AgentEvent::RunFailed { error: msg };
                            return;
                        }
                    };

                    let mut last_text = String::new();
                    let mut failed = false;
                    let mut saw_terminal = false;
                    while let Some(ev) = sub.next().instrument(span.clone()).await {
                        saw_terminal |= ev.is_terminal();
                        match ev {
                            AgentEvent::RunStarted { .. } => {}
                            AgentEvent::RunCompleted { usage } => total.add(usage),
                            AgentEvent::RunFailed { error } => {
                                failed = true;
                                span.record("otel.status_code", "ERROR");
                                yield AgentEvent::RunFailed { error };
                            }
                            AgentEvent::MessageOutput { item } => {
                                if let Some(t) = assistant_text(&item) {
                                    last_text = t;
                                }
                                yield AgentEvent::MessageOutput { item };
                            }
                            other => yield other,
                        }
                    }

                    // Fire OnSubagentStop after this child's stream fully drains.
                    for hook in ctx.hooks().iter() {
                        let _ = hook
                            .on_event(&ctx, &crate::HookEvent::OnSubagentStop {
                                agent: agent.name().to_owned(),
                            })
                            .await;
                    }

                    // Same rule as `AgentAsTool`: a cancelled child with no terminal
                    // event ends this run with no terminal event too.
                    if !saw_terminal && ctx.cancel().is_cancelled() {
                        return;
                    }

                    if failed {
                        if let Some(e) = failure.take() {
                            parent_failure.set(e);
                        }
                        return;
                    }
                    ctx.state().set(key.clone(), last_text);

                    if actions.is_escalated() {
                        span.record("gen_ai.usage.input_tokens", total.input_tokens as i64);
                        span.record("gen_ai.usage.output_tokens", total.output_tokens as i64);
                        yield AgentEvent::RunCompleted { usage: total };
                        return;
                    }
                }
            }

            let err = AgentError::MaxIterationsExceeded { max: max_iterations };
            let msg = err.to_string();
            parent_failure.set(err);
            span.record("otel.status_code", "ERROR");
            yield AgentEvent::RunFailed { error: msg };
        };

        Ok(Box::pin(stream))
    }
}

#[cfg(test)]
mod assistant_text_tests {
    use super::*;

    fn message(content: Vec<ContentPart>) -> Item {
        Item::AssistantMessage {
            content,
            agent: None,
        }
    }

    fn data() -> ContentPart {
        ContentPart::ProviderData {
            provider: "gemini".to_owned(),
            call_id: None,
            data: serde_json::json!({ "thoughtSignature": "SIG_A" }),
        }
    }

    #[test]
    fn provider_data_only_message_has_no_text() {
        assert_eq!(assistant_text(&message(vec![data()])), None);
    }

    #[test]
    fn message_with_text_and_provider_data_keeps_the_text() {
        let item = message(vec![ContentPart::Text { text: "hi".into() }, data()]);
        assert_eq!(assistant_text(&item), Some("hi".to_owned()));
    }

    #[test]
    fn empty_message_keeps_an_empty_text() {
        assert_eq!(assistant_text(&message(vec![])), Some(String::new()));
    }
}

#[cfg(test)]
mod drain_ready_tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// The first poll gives `Pending` with no wake. The next poll gives the item.
    struct ParkOnce {
        parked: bool,
        item: Option<(usize, Option<AgentEvent>)>,
    }

    impl futures_core::Stream for ParkOnce {
        type Item = (usize, Option<AgentEvent>);

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            if self.parked {
                Poll::Ready(self.item.take())
            } else {
                self.parked = true;
                Poll::Pending
            }
        }
    }

    #[test]
    fn drain_polls_a_child_that_has_no_wake() {
        let delta = AgentEvent::TokenDelta {
            text: "late".to_owned(),
        };
        let mut merged = futures_util::stream::select_all([ParkOnce {
            parked: false,
            item: Some((0, Some(delta))),
        }]);
        // The child parks, as in the merge loop before the cancel.
        assert!(matches!(poll_ready_now(&mut merged), ReadyNow::NotReady));
        let mut floor = BranchFloor::new(1);
        let mut out = Vec::new();

        let ended = drain_ready(
            &tracing::Span::none(),
            &mut merged,
            &mut floor,
            &mut out,
            |_, _| {},
        );

        assert_eq!(out.len(), 1, "the drain takes the item of the parked child");
        assert!(ended, "the child ends after its item");
    }
}
