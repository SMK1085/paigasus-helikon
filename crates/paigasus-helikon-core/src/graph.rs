//! `GraphAgent` — a declared DAG of agents; node execution gated by
//! dependencies (SMA-333, ADR-11).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::future::{select, Either};
use futures_util::StreamExt as _;
use tracing::Instrument as _;

use crate::branch_floor::BranchFloor;
use crate::branch_tags::BranchTags;
use crate::workflow::{
    assistant_text, drain_ready, fire_stop_hooks, fire_stop_hooks_from, max_depth, may_yield,
    workflow_run_span, YieldOnce, MAX_QUIET_EVENTS,
};
use crate::{Agent, AgentError, AgentEvent, AgentInput, ContentPart, Item, RunContext, TokenUsage};

/// Errors from [`GraphAgentBuilder::build`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GraphBuildError {
    /// The graph has no nodes.
    #[error("graph has no nodes")]
    Empty,
    /// `.name(…)` was never called.
    #[error("graph has no name")]
    MissingName,
    /// Two nodes share a name.
    #[error("duplicate graph node name: {0}")]
    DuplicateNode(String),
    /// An edge references a node that doesn't exist.
    #[error("unknown graph node in edge: {0}")]
    UnknownNode(String),
    /// The declared edges contain a cycle (node names listed).
    #[error("graph contains a cycle among nodes: {0:?}")]
    Cycle(Vec<String>),
}

/// Builder for [`GraphAgent`].
pub struct GraphAgentBuilder<Ctx> {
    name: Option<String>,
    description: String,
    nodes: Vec<(String, Arc<dyn Agent<Ctx>>)>,
    edges: Vec<(String, String)>,
}

impl<Ctx> GraphAgentBuilder<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    /// Set the graph's agent name (required).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Set the graph's description.
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = d.into();
        self
    }

    /// Add a node.
    pub fn node(mut self, name: impl Into<String>, agent: impl Agent<Ctx> + 'static) -> Self {
        self.nodes.push((name.into(), Arc::new(agent)));
        self
    }

    /// Add a node from a shared agent.
    pub fn shared_node(mut self, name: impl Into<String>, agent: Arc<dyn Agent<Ctx>>) -> Self {
        self.nodes.push((name.into(), agent));
        self
    }

    /// Declare a dependency edge `from → to` (`to` runs after `from`).
    pub fn edge(mut self, from: impl Into<String>, to: impl Into<String>) -> Self {
        self.edges.push((from.into(), to.into()));
        self
    }

    /// Validate (duplicates, unknown endpoints, cycles) and build.
    pub fn build(self) -> Result<GraphAgent<Ctx>, GraphBuildError> {
        let name = self.name.ok_or(GraphBuildError::MissingName)?;
        if self.nodes.is_empty() {
            return Err(GraphBuildError::Empty);
        }
        let mut index: HashMap<String, usize> = HashMap::new();
        for (i, (n, _)) in self.nodes.iter().enumerate() {
            if index.insert(n.clone(), i).is_some() {
                return Err(GraphBuildError::DuplicateNode(n.clone()));
            }
        }
        let n = self.nodes.len();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut seen_edges = HashSet::new();
        for (from, to) in &self.edges {
            let f = *index
                .get(from)
                .ok_or_else(|| GraphBuildError::UnknownNode(from.clone()))?;
            let t = *index
                .get(to)
                .ok_or_else(|| GraphBuildError::UnknownNode(to.clone()))?;
            if seen_edges.insert((f, t)) {
                preds[t].push(f);
                succs[f].push(t);
            }
        }
        // Kahn's algorithm: leftover nodes are on cycles.
        let mut indegree: Vec<usize> = preds.iter().map(Vec::len).collect();
        let mut queue: VecDeque<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
        let mut visited = 0usize;
        while let Some(i) = queue.pop_front() {
            visited += 1;
            for &j in &succs[i] {
                indegree[j] -= 1;
                if indegree[j] == 0 {
                    queue.push_back(j);
                }
            }
        }
        if visited != n {
            let mut cyclic: Vec<String> = indegree
                .iter()
                .enumerate()
                .filter(|(_, d)| **d > 0)
                .map(|(i, _)| self.nodes[i].0.clone())
                .collect();
            cyclic.sort();
            return Err(GraphBuildError::Cycle(cyclic));
        }
        Ok(GraphAgent {
            name,
            description: self.description,
            nodes: self.nodes,
            preds,
            succs,
        })
    }
}

/// A declared DAG of agents with dependency-gated execution.
///
/// **Event order.** The nodes that are ready run at the same time, but their
/// events do not interleave inside a model response. One node at a time holds the
/// floor. A node takes the floor with the first event of a model response. It
/// keeps the floor until the last result of the tool calls of that response. The
/// events of the other nodes wait in a queue, token deltas included. They come
/// out when the floor is free. So the live output of a node can wait while
/// another node holds the floor.
///
/// The `AgentUpdated` event of a node is the first event of that node, and it can
/// also wait. The node then starts before the consumer sees the event. So a
/// consumer that cancels on `AgentUpdated` does not always stop the node. A
/// successor starts after the `RunCompleted` of its last predecessor arrives. The
/// events of each predecessor up to that point come before the events of the
/// successor.
///
/// A graph in a `ParallelAgent` branch, or in a node of another graph, can hold
/// the outer floor for longer. The inner graph swallows the `RunCompleted` of a
/// node that ends with text only. The outer floor then stays held until the inner
/// graph yields its next event. Outside a response, the deltas of two nodes can
/// still interleave. The agent does not promise one block of events for each
/// node. The events of a node that come out keep the order of that node.
///
/// **Source of an event.** Each event of a node has a path that starts with the
/// name of the node, its `AgentUpdated` included. The agent yields
/// [`AgentEvent::BranchChanged`] directly before an event whose path differs
/// from the path of the event before it. A [`crate::BranchTracker`] folds these
/// markers into the path of each event. A node that is itself a `ParallelAgent`
/// or a `GraphAgent` adds its own path elements after the name. The synthesized
/// message, `RunCompleted` and `RunFailed` are from the graph itself and have
/// the empty path. A run that a cancel cuts can end at the path of a node. The
/// markers make the node names visible to each consumer of the stream.
///
/// **Bookkeeping on arrival.** The agent writes `state[<node name>]`, calls the
/// `OnSubagentStop` hook and starts successors when the events of a node arrive.
/// It does not wait until the consumer gets those events. For a node that waits
/// in the queue, all three can come before its events.
/// `RunResult.last_call_usage` follows the order of the yielded events, not the
/// order of arrival.
///
/// A waiting node keeps running. Its tools and handoffs can run before its events
/// reach the consumer. The node can even end before then, and its successors can
/// run. A cancel when such an event arrives does not stop the tools of that node.
/// A host that must stop a tool call uses a `PreToolUse` hook or a permission
/// rule, not the event stream.
///
/// The queue has no size limit. A waiting node and all its descendants can do
/// their full run while another node holds the floor. All their events then wait
/// in memory, token deltas included.
///
/// **Synthetic results.** A node can end with a tool call that has no result. The
/// agent then yields a synthetic `ToolOutputItem` with the cancel text for each
/// open call, directly after the events of the node. This also happens with no
/// cancel. Examples are an `OnHandoff` deny, `MaxHandoffsExceeded`, the depth
/// limit and an unknown handoff target.
///
/// **Stream polling.** All nodes run in the one task that polls the stream of the
/// `GraphAgent`. A host must not make the progress of a tool wait for a stream
/// event of a sibling node. After 64 events in a row with no output, the agent
/// gives control back to the executor once. Then it checks the cancel token.
///
/// **Cancel.** After a cancel, no node starts. If the `run` call of a node is
/// not ready, the agent drops it. The stream can still hold the `AgentUpdated`
/// of that node. The agent does not wait for nodes that are not ready. So a
/// node that ends just after the cancel does not give the graph a terminal
/// event. A direct `run` caller, a workflow parent and `AgentAsTool` see this.
/// The agent takes the events that are ready at once, at most 4096 from the
/// node streams. A marker of a nested agent counts only if it comes directly
/// after another marker of the same node. Then the agent yields the queued
/// events and closes each open round with synthetic results.
///
/// After a cancel, the stream holds no `TokenDelta`, `ReasoningDelta` or
/// `ToolCallDelta`, also not for the node that holds the floor. A finished
/// message holds the same text. If a response did not finish, its text that did
/// not come out before the cancel is lost. `TokioRunner` can lose the events of
/// this flush after the first 4096. A run that ends with `RunCompleted` after a
/// cancel can also miss deltas.
///
/// A cancel can skip `OnSubagentStop`. The hook that the cancel interrupts is
/// not called again. A hook that had not started fires after the flush, if the
/// host still polls the stream. These later hooks do not race the cancel token.
/// So a hook that never returns can hold a direct caller of `run`.
/// `TokioRunner` drops a stream that is not ready.
///
/// **Terminal event after a cancel.** The agent gives no terminal event if the
/// cancel stopped a node from starting, or cut a node before its terminal
/// event. It also gives none if a successor still waits to start. Else it ends
/// as with no cancel in two cases. In the first case, each node stream ended
/// before the end of the flush. In the second case, each started node gave
/// `RunCompleted`, and no node failed. It then yields the aggregate
/// `RunFailed`, or the synthesized message and `RunCompleted`. In all other
/// cases there is no terminal event.
///
/// So a cancel after the last node's `RunCompleted` does not change the result
/// of the agent, if no node failed. Under `TokioRunner`, this also needs each
/// hook that fires after the flush to return at once. Else the runner drops the
/// stream before the terminal event.
pub struct GraphAgent<Ctx> {
    /// The name of the graph.
    name: String,
    /// The description of the graph.
    description: String,
    /// The nodes in the graph, mapping node names to their agent instances.
    nodes: Vec<(String, Arc<dyn Agent<Ctx>>)>,
    /// Predecessor adjacency lists: `preds[i]` is the list of node indices that must complete before node `i`.
    preds: Vec<Vec<usize>>,
    /// Successor adjacency lists: `succs[i]` is the list of node indices that can run after node `i`.
    succs: Vec<Vec<usize>>,
}

impl<Ctx> fmt::Debug for GraphAgent<Ctx> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GraphAgent")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("nodes", &self.nodes.len())
            .field("preds", &self.preds)
            .field("succs", &self.succs)
            .finish()
    }
}

impl<Ctx> GraphAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    /// Start building a graph.
    pub fn builder() -> GraphAgentBuilder<Ctx> {
        GraphAgentBuilder {
            name: None,
            description: String::new(),
            nodes: Vec::new(),
            edges: Vec::new(),
        }
    }
}

#[async_trait]
impl<Ctx> Agent<Ctx> for GraphAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }

    /// Run the graph as a wavefront scheduler: a node starts only after all
    /// its predecessors completed; independent ready nodes run concurrently
    /// (dynamic [`futures_util::stream::SelectAll`]). Each completed node's
    /// final text is written to `ctx.state()[<node name>]` and fed to its
    /// successors as one labeled context message per predecessor. A failed
    /// node's transitive descendants are skipped (never run, no state key);
    /// independent branches still complete, and one aggregate `RunFailed`
    /// names every failed and skipped node. On success, a single synthesized
    /// `MessageOutput` carries the sink output(s) — verbatim for one sink,
    /// deterministic JSON `{sink: text}` for more than one.
    ///
    /// The nodes run at the same time, but the tool round of each node stays
    /// together in the stream. So the events of a node, its `AgentUpdated`
    /// included, can wait. A cancel flushes the waiting events, without the
    /// deltas, and no further node starts. The documentation of `GraphAgent`
    /// gives the full rules for the event order, the cancel and the terminal
    /// event.
    async fn run(
        &self,
        ctx: RunContext<Ctx>,
        input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let name = self.name.clone();
        let nodes = self.nodes.clone();
        let preds = self.preds.clone();
        let succs = self.succs.clone();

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

            let n = nodes.len();
            let mut failures: Vec<Option<crate::FailureSlot>> = vec![None; n];
            let mut running = futures_util::stream::SelectAll::new();
            let mut book = GraphBook::new(&preds);
            // The floor keeps each tool round of a node together in the
            // output. The bookkeeping happens on arrival; the floor only
            // decides when an event is yielded.
            let mut floor = BranchFloor::new(n);
            let mut tags = BranchTags::new(nodes.iter().map(|(name, _)| name.clone()).collect());
            let mut out: Vec<(usize, AgentEvent)> = Vec::new();
            // The events in a row that gave no output.
            let mut quiet = 0usize;

            // Each wait of the graph also waits on the cancel token. Once this
            // future returned `Ready`, it is not polled again: each branch that
            // sees it `Ready` goes to the cancel path.
            let cancel_fut = ctx.cancel().clone().cancelled_owned();
            let mut cancel_fut = std::pin::pin!(cancel_fut);
            // The cancel cut a node: the node did not start, or its stream
            // ended with no terminal event. The run then has no terminal event.
            let mut cut = false;
            // The `OnSubagentStop` hooks to fire after the flush:
            // (node index, index of the first hook still to fire). A hook
            // whose await lost the race to the cancel is not called again.
            let mut pending_stops: Vec<(usize, usize)> = Vec::new();

            // The value is `true` if a cancel ended the loop.
            let cancelled = 'merge: loop {
                // Launch everything currently ready (single start site).
                while let Some(i) = book.ready.pop_front() {
                    // No node starts after a cancel. A consumer can cancel while
                    // `AgentUpdated` is delivered, so check again before `run`.
                    if ctx.cancel().is_cancelled() {
                        cut = true;
                        break 'merge true;
                    }
                    let child = ctx.subagent_child();
                    failures[i] = Some(child.failure_handle());
                    // `AgentUpdated` is the first event of the node. It goes
                    // through the floor, so it does not come inside the round
                    // of another node.
                    floor.offer(
                        i,
                        AgentEvent::AgentUpdated { agent: nodes[i].1.name().to_owned() },
                        &mut out,
                    );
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
                    if ctx.cancel().is_cancelled() {
                        cut = true;
                        break 'merge true;
                    }

                    // Node input = original input + predecessor outputs as
                    // labeled context messages (declared-edge order).
                    let mut messages = input.messages.clone();
                    for &p in &preds[i] {
                        if let Some(text) = &book.finals[p] {
                            messages.push(Item::UserMessage {
                                content: vec![ContentPart::Text {
                                    text: format!("[{} output]\n{}", nodes[p].0, text),
                                }],
                            });
                        }
                    }
                    // `resolutions` is private to `agent.rs`, so struct-update
                    // syntax is unavailable here.
                    let mut node_input = AgentInput::new();
                    node_input.messages = messages;

                    // `run` is polled first. If the token wins, the `run`
                    // future is dropped: a slow start cannot hold the queue.
                    let run = match select(
                        nodes[i].1.run(child, node_input).instrument(span.clone()),
                        cancel_fut.as_mut(),
                    )
                    .await
                    {
                        Either::Left((run, _)) => run,
                        Either::Right(((), _)) => {
                            cut = true;
                            break 'merge true;
                        }
                    };
                    match run {
                        Ok(s) => {
                            book.started[i] = true;
                            running.push(Box::pin(
                                s.map(move |ev| (i, Some(ev)))
                                    .chain(futures_util::stream::once(async move { (i, None) })),
                            )
                                as BoxStream<'static, (usize, Option<AgentEvent>)>);
                        }
                        Err(e) => {
                            // Record into the node's own slot so the aggregate
                            // pass below surfaces this typed error (a direct
                            // `parent_failure.set` here would be overwritten by
                            // the aggregate's last-write-wins `set`).
                            if let Some(f) = &failures[i] {
                                f.set(e);
                            }
                            book.fail(i, &succs);
                            floor.end(i, &mut out);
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
                        }
                    }
                }

                // `running` is polled first: an event that is ready wins over
                // the cancel.
                let next = match select(
                    running.next().instrument(span.clone()),
                    cancel_fut.as_mut(),
                )
                .await
                {
                    Either::Left((next, _)) => next,
                    Either::Right(((), _)) => break true,
                };
                let Some((i, item)) = next else { break false };
                // Go to the cancel path after the floor took this item.
                let mut stop = false;
                match item {
                    // `None` marks the end of node `i`'s stream.
                    None => {
                        // The floor closes the open calls of the node first.
                        floor.end(i, &mut out);
                        // Same rule as `AgentAsTool`: a cancelled node with no
                        // terminal event ends this run with no terminal event,
                        // before any successor starts.
                        if !book.terminal_seen[i] && ctx.cancel().is_cancelled() {
                            cut = true;
                            stop = true;
                        }
                    }
                    Some(ev) => {
                        // The bookkeeping, the release of the successors
                        // included, is complete before the first hook.
                        if book.record(i, &nodes[i].0, &succs, ctx.state(), &ev) {
                            if let Some(from) =
                                fire_stop_hooks(&ctx, nodes[i].1.name(), cancel_fut.as_mut()).await
                            {
                                pending_stops.push((i, from));
                                stop = true;
                            }
                        }
                        floor.offer(i, ev, &mut out);
                    }
                }
                if stop {
                    // The cancel path yields `out`.
                    break true;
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
                if quiet >= MAX_QUIET_EVENTS {
                    // A node that stays ready can fill the queue with no
                    // output and no `Pending`. Give control back to the
                    // executor once, then look at the token: `cancel_fut` is
                    // not polled while `running` stays ready.
                    quiet = 0;
                    YieldOnce::default().await;
                    if ctx.cancel().is_cancelled() {
                        break true;
                    }
                }
            };

            if cancelled {
                // Take the events that are ready at once, with the bookkeeping
                // that needs no wait. A successor can become ready here, but no
                // node starts.
                let ended = drain_ready(&span, &mut running, &mut floor, &mut out, |i, ev| {
                    match ev {
                        None => cut |= !book.terminal_seen[i],
                        Some(ev) => {
                            if book.record(i, &nodes[i].0, &succs, ctx.state(), ev) {
                                pending_stops.push((i, 0));
                            }
                        }
                    }
                });
                if !floor.is_idle() {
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
                        // The token already fired, so the merge loop's
                        // second check is not necessary here.
                        yield marker;
                    }
                    yield e;
                }
                // Best-effort: a runner can drop the stream while a hook waits.
                for &(i, from) in &pending_stops {
                    fire_stop_hooks_from(&ctx, nodes[i].1.name(), from).await;
                }
                // The run is complete only if no node was cut, no successor
                // waits, and no node can still give an event that changes the
                // result. A node can wait after its `RunCompleted`.
                if cut || !book.ready.is_empty() || !(ended || book.all_completed()) {
                    return;
                }
                // Else leave through the normal end below.
            }
            debug_assert!(floor.is_idle(), "the graph floor is empty at the end of the merge");
            let GraphBook { finals, skipped, failed_nodes, total, .. } = book;

            if !failed_nodes.is_empty() {
                let first_err = failed_nodes
                    .iter()
                    .find_map(|&i| failures[i].as_ref().and_then(|f| f.take()))
                    .unwrap_or_else(|| AgentError::Other(anyhow::anyhow!("a graph node failed")));
                let mut failed_names: Vec<&str> =
                    failed_nodes.iter().map(|&i| nodes[i].0.as_str()).collect();
                failed_names.sort_unstable();
                let mut skipped_names: Vec<&str> = skipped
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| **s)
                    .map(|(i, _)| nodes[i].0.as_str())
                    .collect();
                skipped_names.sort_unstable();
                let msg = format!(
                    "graph node(s) {failed_names:?} failed ({first_err}); skipped downstream: {skipped_names:?}"
                );
                parent_failure.set(first_err);
                span.record("otel.status_code", "ERROR");
                if let Some(marker) = tags.mark(None) {
                    yield marker;
                }
                yield AgentEvent::RunFailed { error: msg };
                return;
            }

            // Deterministic synthesized final message from the sinks.
            let mut sink_outputs: BTreeMap<String, String> = BTreeMap::new();
            for i in 0..n {
                if succs[i].is_empty() {
                    sink_outputs.insert(nodes[i].0.clone(), finals[i].clone().unwrap_or_default());
                }
            }
            let final_text = if sink_outputs.len() == 1 {
                sink_outputs.into_values().next().unwrap_or_default()
            } else {
                serde_json::to_string(&sink_outputs).unwrap_or_else(|_| "{}".to_owned())
            };
            if let Some(marker) = tags.mark(None) {
                yield marker;
            }
            // `RunCompleted` follows with the same path, so it needs no marker.
            yield AgentEvent::MessageOutput {
                item: Item::AssistantMessage {
                    content: vec![ContentPart::Text { text: final_text }],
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

/// Mark all transitive descendants of `i` as skipped.
fn mark_skipped(i: usize, succs: &[Vec<usize>], skipped: &mut [bool]) {
    let mut stack = vec![i];
    while let Some(k) = stack.pop() {
        for &j in &succs[k] {
            if !skipped[j] {
                skipped[j] = true;
                stack.push(j);
            }
        }
    }
}

/// The bookkeeping of the graph. It happens when an event arrives, before the
/// floor decides when the event is yielded.
struct GraphBook {
    /// The predecessors of each node that did not complete yet.
    indegree: Vec<usize>,
    /// The nodes that can start now.
    ready: VecDeque<usize>,
    /// The last text of each node.
    finals: Vec<Option<String>>,
    /// The stream of the node started.
    started: Vec<bool>,
    /// The node gave a terminal event.
    terminal_seen: Vec<bool>,
    /// The node gave `RunCompleted`.
    completed: Vec<bool>,
    /// The nodes that failed, in arrival order.
    failed_nodes: Vec<usize>,
    /// A predecessor of the node failed, so the node never runs.
    skipped: Vec<bool>,
    /// The usage sum of the completed nodes.
    total: TokenUsage,
}

impl GraphBook {
    fn new(preds: &[Vec<usize>]) -> Self {
        let n = preds.len();
        let indegree: Vec<usize> = preds.iter().map(Vec::len).collect();
        Self {
            ready: (0..n).filter(|&i| indegree[i] == 0).collect(),
            indegree,
            finals: vec![None; n],
            started: vec![false; n],
            terminal_seen: vec![false; n],
            completed: vec![false; n],
            failed_nodes: Vec::new(),
            skipped: vec![false; n],
            total: TokenUsage::default(),
        }
    }

    /// Record the event `ev` of node `i` (state key `key`). `RunCompleted`
    /// releases the successors into `ready`. Returns `true` if the node ended
    /// (`RunCompleted` or `RunFailed`), so that its `OnSubagentStop` hooks must
    /// fire.
    fn record(
        &mut self,
        i: usize,
        key: &str,
        succs: &[Vec<usize>],
        state: &crate::SessionState,
        ev: &AgentEvent,
    ) -> bool {
        self.terminal_seen[i] |= ev.is_terminal();
        match ev {
            AgentEvent::MessageOutput { item } => {
                if let Some(t) = assistant_text(item) {
                    self.finals[i] = Some(t);
                }
                false
            }
            AgentEvent::RunCompleted { usage } => {
                self.completed[i] = true;
                self.total.add(*usage);
                state.set(key.to_owned(), self.finals[i].clone().unwrap_or_default());
                for &j in &succs[i] {
                    self.indegree[j] -= 1;
                    if self.indegree[j] == 0 && !self.skipped[j] {
                        self.ready.push_back(j);
                    }
                }
                true
            }
            AgentEvent::RunFailed { .. } => {
                self.fail(i, succs);
                true
            }
            _ => false,
        }
    }

    /// Record that node `i` failed. Its descendants never run.
    fn fail(&mut self, i: usize, succs: &[Vec<usize>]) {
        self.failed_nodes.push(i);
        mark_skipped(i, succs, &mut self.skipped);
    }

    /// `true` if each started node gave `RunCompleted` and no node failed.
    fn all_completed(&self) -> bool {
        self.failed_nodes.is_empty()
            && self
                .started
                .iter()
                .zip(&self.completed)
                .all(|(s, c)| !s || *c)
    }
}
