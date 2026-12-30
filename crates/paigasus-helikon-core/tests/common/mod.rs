//! Shared test fixtures for SMA-314 integration tests. Compiled once
//! per test binary via `#[path = "common/mod.rs"] mod common;` at the
//! top of each integration test file.

#![allow(dead_code, clippy::type_complexity)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::{stream, StreamExt as _};

use paigasus_helikon_core::{
    project, Agent, AgentError, AgentEvent, AgentInput, BranchTracker, CancellationToken,
    ContentPart, ConversationSnapshot, FinishReason, Item, LlmAgent, Model, ModelCapabilities,
    ModelError, ModelEvent, ModelRequest, PermissionDecision, PermissionPolicy, RunContext,
    SequenceId, Session, SessionError, SessionEvent, SessionRecorder, TokenUsage, Tool,
    ToolContext, ToolError, ToolOutput,
};
use serde_json::json;
use tokio::sync::Notify;

/// A scripted [`Model`] that emits a pre-recorded sequence of
/// [`ModelEvent`]s per call to [`Model::invoke`]. Pop one script per
/// invocation; running out of scripts yields a `ModelError`.
pub struct MockModel {
    scripts: Mutex<VecDeque<Vec<ModelEvent>>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl MockModel {
    pub fn with_scripts(scripts: Vec<Vec<ModelEvent>>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(VecDeque::from(scripts)),
            requests: Mutex::new(Vec::new()),
        })
    }

    /// Every request this model received, in call order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl Model for MockModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        self.requests.lock().unwrap().push(request);
        let script = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ModelError::Other(anyhow::anyhow!("no more scripted responses")))?;
        Ok(Box::pin(stream::iter(script.into_iter().map(Ok))))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// A [`Tool`] that records every invocation and returns a static
/// `serde_json::Value` as its output.
pub struct MockTool {
    name: String,
    description: String,
    schema: serde_json::Value,
    invocations: Mutex<Vec<(serde_json::Value, Instant)>>,
    output: serde_json::Value,
}

impl MockTool {
    pub fn new(name: &str, output: serde_json::Value) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            description: format!("mock tool {name}"),
            schema: serde_json::json!({"type": "object"}),
            invocations: Mutex::new(Vec::new()),
            output,
        })
    }

    pub fn invocations(&self) -> Vec<(serde_json::Value, Instant)> {
        self.invocations.lock().unwrap().clone()
    }
}

#[async_trait]
impl<Ctx> Tool<Ctx> for MockTool
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }

    async fn invoke(
        &self,
        _ctx: &ToolContext<Ctx>,
        args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.invocations
            .lock()
            .unwrap()
            .push((args, Instant::now()));
        Ok(ToolOutput::new(self.output.clone()))
    }
}

/// A [`Tool`] that synchronizes its invocations through a
/// [`tokio::sync::Barrier`]. Use with `Barrier::new(N)` and N tool
/// instances to verify concurrent execution: if the tools run
/// serially, the first invocation blocks forever waiting for the
/// second waiter.
pub struct MockToolBarrier {
    name: String,
    description: String,
    schema: serde_json::Value,
    barrier: Arc<tokio::sync::Barrier>,
}

impl MockToolBarrier {
    pub fn new(name: &str, barrier: Arc<tokio::sync::Barrier>) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            description: format!("barrier-synced mock tool {name}"),
            schema: serde_json::json!({"type": "object"}),
            barrier,
        })
    }
}

#[async_trait]
impl<Ctx> Tool<Ctx> for MockToolBarrier
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }

    async fn invoke(
        &self,
        _ctx: &ToolContext<Ctx>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.barrier.wait().await;
        Ok(ToolOutput::new(serde_json::json!({"ok": true})))
    }
}

/// A no-op [`Session`] implementation. `append` discards;
/// `events` / `snapshot` return empty.
pub struct NoopSession;

#[async_trait]
impl Session for NoopSession {
    async fn append(&self, _events: &[SessionEvent]) -> Result<(), SessionError> {
        Ok(())
    }

    async fn events(&self, _since: Option<SequenceId>) -> Result<Vec<SessionEvent>, SessionError> {
        Ok(Vec::new())
    }

    async fn snapshot(&self) -> Result<ConversationSnapshot, SessionError> {
        Ok(ConversationSnapshot::default())
    }
}

/// Build a minimal [`RunContext`] suitable for integration tests.
pub fn noop_run_context<Ctx>() -> RunContext<Ctx>
where
    Ctx: Default + Send + Sync + 'static,
{
    RunContext::ephemeral(Ctx::default()).with_session(Arc::new(NoopSession))
}

use std::sync::atomic::{AtomicUsize, Ordering};

/// A [`Tool`] that tracks how many instances run concurrently. Each
/// invocation bumps `current`, records the running peak into `max`, yields
/// several times (so the scheduler can interleave peers), then decrements.
pub struct ConcurrencyProbe {
    name: String,
    description: String,
    schema: serde_json::Value,
    current: Arc<AtomicUsize>,
    max: Arc<AtomicUsize>,
}

impl ConcurrencyProbe {
    pub fn new(name: &str, current: Arc<AtomicUsize>, max: Arc<AtomicUsize>) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            description: format!("concurrency probe {name}"),
            schema: serde_json::json!({"type": "object"}),
            current,
            max,
        })
    }
}

#[async_trait]
impl<Ctx> Tool<Ctx> for ConcurrencyProbe
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }

    async fn invoke(
        &self,
        _ctx: &ToolContext<Ctx>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        self.max.fetch_max(now, Ordering::SeqCst);
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        self.current.fetch_sub(1, Ordering::SeqCst);
        Ok(ToolOutput::new(serde_json::json!({"ok": true})))
    }
}

/// Build a `TokenUsage` with `input_tokens == total_tokens == total` (the other
/// fields zero). Constructed via `default()` + field assignment because
/// `TokenUsage` is `#[non_exhaustive]` (no struct-literal construction off-crate).
pub fn usage_total(total: u64) -> TokenUsage {
    let mut u = TokenUsage::default();
    u.input_tokens = total;
    u.total_tokens = total;
    u
}

/// An `AgentEvent::MessageOutput` carrying an assistant text message.
pub fn assistant_msg(agent: &str, text: &str) -> AgentEvent {
    AgentEvent::MessageOutput {
        item: Item::AssistantMessage {
            content: vec![ContentPart::Text {
                text: text.to_owned(),
            }],
            agent: Some(agent.to_owned()),
        },
    }
}

/// The canonical "ran and finished" event sequence: `RunStarted`, one
/// `MessageOutput` with `text`, then `RunCompleted` carrying `usage_total(total)`.
pub fn msg_and_complete(agent: &str, text: &str, total: u64) -> Vec<AgentEvent> {
    vec![
        AgentEvent::RunStarted {
            agent: agent.to_owned(),
        },
        assistant_msg(agent, text),
        AgentEvent::RunCompleted {
            usage: usage_total(total),
        },
    ]
}

/// A scripted [`Agent`]: its `run` evaluates `behavior(&ctx)` once (which may read
/// `ctx.state()`, call `ctx.actions().escalate()`, or set `ctx.failure_handle()`),
/// then streams the returned events. No model required.
pub struct MockAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    name: String,
    description: String,
    behavior: Arc<dyn Fn(&RunContext<Ctx>) -> Vec<AgentEvent> + Send + Sync>,
}

impl<Ctx> MockAgent<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    pub fn new(
        name: &str,
        behavior: impl Fn(&RunContext<Ctx>) -> Vec<AgentEvent> + Send + Sync + 'static,
    ) -> MockAgent<Ctx> {
        MockAgent {
            name: name.to_owned(),
            description: format!("mock agent {name}"),
            behavior: Arc::new(behavior),
        }
    }
}

#[async_trait]
impl<Ctx> Agent<Ctx> for MockAgent<Ctx>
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
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let events = (self.behavior)(&ctx);
        Ok(Box::pin(stream::iter(events)))
    }
}

/// A [`Tool`] that calls `ctx.actions().escalate()` and returns `{"escalated": true}`.
pub struct EscalatingTool {
    name: String,
    schema: serde_json::Value,
}

impl EscalatingTool {
    pub fn new(name: &str) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_owned(),
            schema: serde_json::json!({"type": "object"}),
        })
    }
}

#[async_trait]
impl<Ctx> Tool<Ctx> for EscalatingTool
where
    Ctx: Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "Signals the enclosing loop to stop."
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        ctx: &ToolContext<Ctx>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        ctx.actions().escalate();
        Ok(ToolOutput::new(serde_json::json!({"escalated": true})))
    }
}

/// Defers every call to tool `b`; allows the rest.
pub struct DeferB;

#[async_trait]
impl PermissionPolicy<()> for DeferB {
    async fn check(
        &self,
        _ctx: &RunContext<()>,
        tool: &str,
        _args: &serde_json::Value,
    ) -> PermissionDecision {
        if tool == "b" {
            PermissionDecision::Defer {
                prompt: "pay?".to_owned(),
            }
        } else {
            PermissionDecision::Allow
        }
    }
}

/// Drain `stream` with no runner. Fire `token` when an `AgentUpdated`
/// arrives, then keep polling. Return every event.
pub async fn collect_cancel_on_agent_updated(
    mut stream: BoxStream<'static, AgentEvent>,
    token: &CancellationToken,
) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        if matches!(ev, AgentEvent::AgentUpdated { .. }) {
            token.cancel();
        }
        events.push(ev);
    }
    events
}

/// The agent names of the `AgentUpdated` events, in order.
pub fn agent_updated_names(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::AgentUpdated { agent } => Some(agent.clone()),
            _ => None,
        })
        .collect()
}

// --- SMA-979 / SMA-997: helpers for the merge tests ---

/// The text of a synthetic cancel result (core's `CANCELLED_TOOL_CALL_TEXT`).
pub const CANCELLED_TOOL_CALL_TEXT: &str = "tool call did not complete (run cancelled/timed out)";

/// The kind of one semantic item, for the round checks.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Msg,
    Call(String),
    Result(String),
    /// An `AgentUpdated` of the agent.
    Updated,
}

/// The owner of a call id: the part before the first `_`.
pub fn call_owner(call_id: &str) -> String {
    call_id.split('_').next().unwrap_or(call_id).to_owned()
}

/// The owner and kind of each message, call and result, in order. Other
/// events are skipped.
pub fn owner_seq_events(events: &[AgentEvent]) -> Vec<(String, Kind)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::MessageOutput { item } => owner_kind(item),
            AgentEvent::ToolCallItem { item } => owner_kind(item),
            AgentEvent::ToolOutputItem { item } => owner_kind(item),
            _ => None,
        })
        .collect()
}

/// Like `owner_seq_events`, and an `AgentUpdated` is an item of its agent
/// with `Kind::Updated`.
pub fn owner_seq_with_updates(events: &[AgentEvent]) -> Vec<(String, Kind)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::AgentUpdated { agent } => Some((agent.clone(), Kind::Updated)),
            other => owner_seq_events(std::slice::from_ref(other)).pop(),
        })
        .collect()
}

/// The owner and kind of each message, call and result of a projected log.
pub fn owner_seq_items(items: &[Item]) -> Vec<(String, Kind)> {
    items.iter().filter_map(owner_kind).collect()
}

pub fn owner_kind(item: &Item) -> Option<(String, Kind)> {
    match item {
        Item::AssistantMessage { agent, .. } => {
            Some((agent.clone().unwrap_or_else(|| "?".to_owned()), Kind::Msg))
        }
        Item::ToolCall { call_id, .. } => Some((call_owner(call_id), Kind::Call(call_id.clone()))),
        Item::ToolResult { call_id, .. } => {
            Some((call_owner(call_id), Kind::Result(call_id.clone())))
        }
        _ => None,
    }
}

/// G1: for each owner, no item of another owner comes inside a round of
/// that owner. A round starts at a message or a call of the owner (with no
/// open calls) and ends at the result that answers its last open call. A
/// round that starts at a message with no call after it is the message only.
/// A `Kind::Updated` item never opens, extends or closes a round of its own
/// agent. Inside a round of another owner it fails the check.
pub fn assert_rounds_contiguous(seq: &[(String, Kind)]) {
    let mut owners: Vec<&String> = seq.iter().map(|(o, _)| o).collect();
    owners.sort();
    owners.dedup();
    for owner in owners {
        let positions: Vec<usize> = seq
            .iter()
            .enumerate()
            .filter(|(_, (o, kind))| o == owner && *kind != Kind::Updated)
            .map(|(p, _)| p)
            .collect();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        let mut open: Vec<String> = Vec::new();
        let mut start: Option<usize> = None;
        for (k, &p) in positions.iter().enumerate() {
            let kind = &seq[p].1;
            match (start, kind) {
                (None, Kind::Msg) => {
                    let next_is_call = positions
                        .get(k + 1)
                        .is_some_and(|&q| matches!(seq[q].1, Kind::Call(_)));
                    if next_is_call {
                        start = Some(p);
                    } else {
                        spans.push((p, p));
                    }
                }
                (None, Kind::Call(id)) => {
                    start = Some(p);
                    open.push(id.clone());
                }
                (None, Kind::Result(_)) => {}
                // Not in `positions`.
                (_, Kind::Updated) => {}
                (Some(_), Kind::Msg) => {}
                (Some(_), Kind::Call(id)) => open.push(id.clone()),
                (Some(s), Kind::Result(id)) => {
                    if let Some(at) = open.iter().position(|c| c == id) {
                        open.remove(at);
                    }
                    if open.is_empty() {
                        spans.push((s, p));
                        start = None;
                    }
                }
            }
        }
        if let (Some(s), Some(&last)) = (start, positions.last()) {
            spans.push((s, last));
        }
        for (s, e) in spans {
            assert!(
                seq[s..=e].iter().all(|(o, _)| o == owner),
                "a round of {owner} at {s}..={e} holds an item of another owner: {seq:#?}"
            );
        }
    }
}

/// A short label of a message, call or result.
pub fn label(ev: &AgentEvent) -> Option<String> {
    match ev {
        AgentEvent::MessageOutput {
            item: Item::AssistantMessage { agent, content },
        } => {
            let text: String = content
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            Some(format!("msg:{}:{text}", agent.as_deref().unwrap_or("?")))
        }
        AgentEvent::ToolCallItem {
            item: Item::ToolCall { call_id, .. },
        } => Some(format!("call:{call_id}")),
        AgentEvent::ToolOutputItem {
            item: Item::ToolResult { call_id, .. },
        } => Some(format!("res:{call_id}")),
        _ => None,
    }
}

/// G2/G3: the messages, calls and results of `owner` come out once each, in
/// the branch order.
pub fn assert_per_branch_order(events: &[AgentEvent], owner: &str, expected: &[&str]) {
    let got: Vec<String> = events
        .iter()
        .filter(|ev| {
            owner_seq_events(std::slice::from_ref(*ev))
                .first()
                .is_some_and(|(o, _)| o == owner)
        })
        .filter_map(label)
        .collect();
    assert_eq!(
        got, expected,
        "the order of branch {owner}; all: {events:#?}"
    );
}

pub fn call_ev(call_id: &str) -> AgentEvent {
    AgentEvent::ToolCallItem {
        item: Item::ToolCall {
            call_id: call_id.to_owned(),
            name: "t".to_owned(),
            args: json!({}),
        },
    }
}

pub fn result_ev(call_id: &str) -> AgentEvent {
    AgentEvent::ToolOutputItem {
        item: Item::ToolResult {
            call_id: call_id.to_owned(),
            content: vec![ContentPart::Text {
                text: format!("out {call_id}"),
            }],
        },
    }
}

/// A head message and a parallel batch of two calls, then the results.
pub fn long_round(owner: &str) -> Vec<AgentEvent> {
    vec![
        AgentEvent::RunStarted {
            agent: owner.to_owned(),
        },
        AgentEvent::ModelUsage {
            usage: usage_total(1),
        },
        assistant_msg(owner, &format!("{owner} head")),
        call_ev(&format!("{owner}_1")),
        call_ev(&format!("{owner}_2")),
        result_ev(&format!("{owner}_1")),
        result_ev(&format!("{owner}_2")),
        AgentEvent::RunCompleted {
            usage: usage_total(1),
        },
    ]
}

/// One round with a single call.
pub fn short_round(owner: &str) -> Vec<AgentEvent> {
    vec![
        AgentEvent::RunStarted {
            agent: owner.to_owned(),
        },
        AgentEvent::ModelUsage {
            usage: usage_total(1),
        },
        assistant_msg(owner, &format!("{owner} head")),
        call_ev(&format!("{owner}_1")),
        result_ev(&format!("{owner}_1")),
        AgentEvent::RunCompleted {
            usage: usage_total(1),
        },
    ]
}

/// Four messages `b1` to `b4` of `b`.
pub fn four_messages() -> Vec<AgentEvent> {
    let mut v = vec![AgentEvent::RunStarted {
        agent: "b".to_owned(),
    }];
    for t in ["b1", "b2", "b3", "b4"] {
        v.push(assistant_msg("b", t));
    }
    v.push(AgentEvent::RunCompleted {
        usage: usage_total(0),
    });
    v
}

pub async fn run_all(agent: &dyn Agent<()>, ctx: RunContext<()>) -> Vec<AgentEvent> {
    agent
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await
}

/// The items that the session log of a run of `root` gives.
pub fn projected_items(root: &str, events: &[AgentEvent]) -> Vec<Item> {
    let mut recorder = SessionRecorder::new(root);
    for ev in events {
        recorder.observe(ev);
    }
    let stored = recorder.drain();
    project(&stored).messages
}

/// A branch that yields its events, then waits for ever with no terminal
/// event (as a branch that waits in a tool).
pub struct HangAfter {
    pub name: String,
    pub events: Vec<AgentEvent>,
}

impl HangAfter {
    pub fn new(name: &str, events: Vec<AgentEvent>) -> Self {
        Self {
            name: name.to_owned(),
            events,
        }
    }
}

#[async_trait::async_trait]
impl Agent<()> for HangAfter {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "yields its events, then hangs"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        Ok(Box::pin(
            futures_util::stream::iter(self.events.clone()).chain(futures_util::stream::pending()),
        ))
    }
}

/// A head message and two calls of `owner`, with no results.
pub fn open_round(owner: &str) -> Vec<AgentEvent> {
    vec![
        AgentEvent::RunStarted {
            agent: owner.to_owned(),
        },
        AgentEvent::ModelUsage {
            usage: usage_total(1),
        },
        assistant_msg(owner, &format!("{owner} head")),
        call_ev(&format!("{owner}_1")),
        call_ev(&format!("{owner}_2")),
    ]
}

/// The labels of the messages, calls and results, in order. A synthetic
/// cancel result has the label `cancelled:<call id>`.
pub fn labels(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::ToolOutputItem {
                item: Item::ToolResult { call_id, content },
            } if matches!(content.as_slice(), [ContentPart::Text { text }] if text == CANCELLED_TOOL_CALL_TEXT) => {
                Some(format!("cancelled:{call_id}"))
            }
            other => label(other),
        })
        .collect()
}

pub async fn collect_within_5s(agent: &dyn Agent<()>, ctx: RunContext<()>) -> Vec<AgentEvent> {
    tokio::time::timeout(std::time::Duration::from_secs(5), run_all(agent, ctx))
        .await
        .expect("the stream ends within 5 s")
}

/// A hook that never returns on `OnSubagentStop`.
pub struct PendingStopHook;

#[async_trait::async_trait]
impl paigasus_helikon_core::Hook<()> for PendingStopHook {
    async fn on_event(
        &self,
        _ctx: &RunContext<()>,
        event: &paigasus_helikon_core::HookEvent,
    ) -> paigasus_helikon_core::HookDecision {
        if matches!(
            event,
            paigasus_helikon_core::HookEvent::OnSubagentStop { .. }
        ) {
            std::future::pending::<()>().await;
        }
        paigasus_helikon_core::HookDecision::Allow
    }
}

/// A hook that records the agent of each `OnSubagentStop`.
#[derive(Clone, Default)]
pub struct StopCounter(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl StopCounter {
    pub fn stops(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl paigasus_helikon_core::Hook<()> for StopCounter {
    async fn on_event(
        &self,
        _ctx: &RunContext<()>,
        event: &paigasus_helikon_core::HookEvent,
    ) -> paigasus_helikon_core::HookDecision {
        if let paigasus_helikon_core::HookEvent::OnSubagentStop { agent } = event {
            self.0.lock().unwrap().push(agent.clone());
        }
        paigasus_helikon_core::HookDecision::Allow
    }
}

/// A stream that wakes itself and returns `Pending` the given number of times,
/// then ends. `select_all` polls a self-woken branch again in the same poll
/// while another branch is in the set, so one self-wake can stay hidden. With
/// two or more, `select_all` itself returns a self-woken `Pending`.
pub struct SelfWakeTimes(pub u8);

impl futures_util::Stream for SelfWakeTimes {
    type Item = AgentEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<AgentEvent>> {
        if self.0 == 0 {
            std::task::Poll::Ready(None)
        } else {
            self.0 -= 1;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

/// A branch that fires the token when it starts, yields its head, returns
/// self-woken `Pending`s, then yields its tail.
pub struct CancelThenPauseOnce {
    pub name: String,
    pub token: paigasus_helikon_core::CancellationToken,
}

#[async_trait::async_trait]
impl Agent<()> for CancelThenPauseOnce {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "fires the token, then pauses with self-wakes"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        self.token.cancel();
        let mut events = msg_and_complete(&self.name, "B", 0);
        let tail = events.split_off(events.len() - 1);
        Ok(Box::pin(
            futures_util::stream::iter(events)
                .chain(SelfWakeTimes(3))
                .chain(futures_util::stream::iter(tail)),
        ))
    }
}

/// The most items that `AlwaysReady` gives. The bound lets the code before
/// the fix end the test with a failed assertion, not a hang.
pub const READY_ITEMS: usize = 200_000;

/// The merge loop yields to the consumer after this many events in a row
/// that give no output (the private const of the merge loop).
pub const QUIET_BOUND: usize = 64;

/// The most items that the cancel drain takes (the private const of the
/// merge loop).
pub const DRAIN_BOUND: usize = 4096;

/// A branch stream that is always ready: `RunStarted`, then token deltas, up
/// to `READY_ITEMS` items. It counts the items it gave. At item `cancel_at`
/// it fires the token. With `pause`, it then returns self-woken `Pending`
/// three times, so that the merge loop sees the cancel at once.
pub struct ReadyStream {
    pub given: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub cancel_at: Option<(usize, paigasus_helikon_core::CancellationToken)>,
    pub pause: bool,
    pub pauses: u8,
}

impl futures_util::Stream for ReadyStream {
    type Item = AgentEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<AgentEvent>> {
        if self.pauses > 0 {
            self.pauses -= 1;
            cx.waker().wake_by_ref();
            return std::task::Poll::Pending;
        }
        let n = self.given.load(std::sync::atomic::Ordering::SeqCst);
        if n >= READY_ITEMS {
            return std::task::Poll::Ready(None);
        }
        let ev = if n == 0 {
            AgentEvent::RunStarted {
                agent: "b".to_owned(),
            }
        } else {
            AgentEvent::TokenDelta {
                text: "x".to_owned(),
            }
        };
        self.given.store(n + 1, std::sync::atomic::Ordering::SeqCst);
        let fire = matches!(&self.cancel_at, Some((at, _)) if *at == n + 1);
        if fire {
            if let Some((_, token)) = &self.cancel_at {
                token.cancel();
            }
            if self.pause {
                self.pauses = 3;
            }
        }
        std::task::Poll::Ready(Some(ev))
    }
}

/// A branch agent with a `ReadyStream`.
pub struct AlwaysReady {
    pub given: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub cancel_at: Option<(usize, paigasus_helikon_core::CancellationToken)>,
    pub pause: bool,
}

impl AlwaysReady {
    pub fn new(given: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
        Self {
            given: given.clone(),
            cancel_at: None,
            pause: false,
        }
    }

    pub fn cancel_at(
        mut self,
        at: usize,
        token: &paigasus_helikon_core::CancellationToken,
    ) -> Self {
        self.cancel_at = Some((at, token.clone()));
        self
    }

    pub fn pause_after_cancel(mut self) -> Self {
        self.pause = true;
        self
    }
}

#[async_trait::async_trait]
impl Agent<()> for AlwaysReady {
    fn name(&self) -> &str {
        "b"
    }
    fn description(&self) -> &str {
        "always ready"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        Ok(Box::pin(ReadyStream {
            given: self.given.clone(),
            cancel_at: self.cancel_at.clone(),
            pause: self.pause,
            pauses: 0,
        }))
    }
}

/// A stream whose first poll gives `Pending` with no wake. It sends `parked` in
/// that poll. The next poll, if one comes, gives the events.
///
/// It is the state of a nested agent after a cancel from another thread: the
/// token is set, but the wake of the agent did not come yet.
struct ParkedStream {
    parked: Option<Arc<tokio::sync::Notify>>,
    events: VecDeque<AgentEvent>,
}

impl futures_util::Stream for ParkedStream {
    type Item = AgentEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<AgentEvent>> {
        if let Some(parked) = self.parked.take() {
            parked.notify_one();
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(self.events.pop_front())
        }
    }
}

/// The agent `n` with a `ParkedStream` that gives the message `late` and
/// `RunCompleted`.
pub struct ParkedAgent {
    pub parked: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Agent<()> for ParkedAgent {
    fn name(&self) -> &str {
        "n"
    }
    fn description(&self) -> &str {
        "parks with no wake, then has a finished message"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        Ok(Box::pin(ParkedStream {
            parked: Some(self.parked.clone()),
            events: msg_and_complete("n", "late", 0).into(),
        }))
    }
}

/// The agent `c` that waits for `parked`, fires the token and then hangs.
pub struct CancelWhenParked {
    pub parked: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Agent<()> for CancelWhenParked {
    fn name(&self) -> &str {
        "c"
    }
    fn description(&self) -> &str {
        "fires the token after its sibling parked"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let parked = self.parked.clone();
        Ok(Box::pin(stream::once(async move {
            parked.notified().await;
            ctx.cancel().cancel();
            std::future::pending::<AgentEvent>().await
        })))
    }
}

// --- Scripted agents for the cancel tests (SMA-997, SMA-1017) ---

/// One step of a `Script` agent stream.
#[derive(Clone)]
pub enum Step {
    /// Yield these events.
    Emit(Vec<AgentEvent>),
    /// Send the signal. The consumer of the stream took all events before this
    /// step.
    Signal(Arc<Notify>),
    /// Wait for the signal.
    Wait(Arc<Notify>),
    /// Fire the cancel token of the run.
    Cancel,
    /// Wait for this time.
    Sleep(std::time::Duration),
    /// Return `Pending` three times, each with a self-wake. After `Cancel`, the
    /// merge loop sees the cancel here, and the drain takes the next steps.
    Pause,
    /// Wait for ever.
    Hang,
}

/// An agent that does its steps in order. Signals fix the order of the events
/// of two agents.
pub struct Script {
    name: &'static str,
    steps: Vec<Step>,
}

impl Script {
    pub fn new(name: &'static str, steps: Vec<Step>) -> Self {
        Self { name, steps }
    }

    /// Yield `first`, send `open`, wait for `gate`, then yield `rest`.
    pub fn gate(
        name: &'static str,
        first: Vec<AgentEvent>,
        open: &Arc<Notify>,
        gate: &Arc<Notify>,
        rest: Vec<AgentEvent>,
    ) -> Self {
        Self::new(
            name,
            vec![
                Step::Emit(first),
                Step::Signal(open.clone()),
                Step::Wait(gate.clone()),
                Step::Emit(rest),
            ],
        )
    }

    /// Wait for `signal`, then yield `events`.
    pub fn after(name: &'static str, signal: &Arc<Notify>, events: Vec<AgentEvent>) -> Self {
        Self::new(name, vec![Step::Wait(signal.clone()), Step::Emit(events)])
    }
}

#[async_trait::async_trait]
impl Agent<()> for Script {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "does its steps in order"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let steps = self.steps.clone();
        Ok(Box::pin(async_stream::stream! {
            for step in steps {
                match step {
                    Step::Emit(events) => {
                        for ev in events {
                            yield ev;
                        }
                    }
                    Step::Signal(signal) => signal.notify_one(),
                    Step::Wait(signal) => signal.notified().await,
                    Step::Cancel => ctx.cancel().cancel(),
                    Step::Sleep(time) => tokio::time::sleep(time).await,
                    Step::Pause => {
                        SelfWakeTimes(3).next().await;
                    }
                    Step::Hang => std::future::pending::<()>().await,
                }
            }
        }))
    }
}

/// The position of the first event with the label `want`.
pub fn label_at(events: &[AgentEvent], want: &str) -> usize {
    events
        .iter()
        .position(|e| label(e).as_deref() == Some(want))
        .unwrap_or_else(|| panic!("no {want}: {events:#?}"))
}

/// One token delta.
pub fn token_delta() -> AgentEvent {
    AgentEvent::TokenDelta {
        text: "x".to_owned(),
    }
}

/// `true` for each of the three delta events.
pub fn is_delta(ev: &AgentEvent) -> bool {
    matches!(
        ev,
        AgentEvent::TokenDelta { .. }
            | AgentEvent::ReasoningDelta { .. }
            | AgentEvent::ToolCallDelta { .. }
    )
}

/// `a` opens a round, sends `open`, waits for `gate`, then closes the round.
pub fn closing_a(open: &Arc<Notify>, gate: &Arc<Notify>) -> Script {
    Script::gate(
        "a",
        open_round("a"),
        open,
        gate,
        vec![
            result_ev("a_1"),
            result_ev("a_2"),
            AgentEvent::RunCompleted {
                usage: usage_total(1),
            },
        ],
    )
}

/// An agent that opens a round, sends each signal of `open`, then hangs. It is
/// `HangAfter` with a signal: at the signal the agent holds the floor.
pub fn hanging(name: &'static str, open: &[&Arc<Notify>]) -> Script {
    let mut steps = vec![Step::Emit(open_round(name))];
    steps.extend(open.iter().map(|s| Step::Signal(Arc::clone(s))));
    steps.push(Step::Hang);
    Script::new(name, steps)
}

/// No delta comes after `res:a_2`, and the round of `b` is complete.
pub fn assert_no_delta_and_the_round_of_b(events: &[AgentEvent]) {
    let after = &events[label_at(events, "res:a_2") + 1..];
    let deltas = after.iter().filter(|e| is_delta(e)).count();
    assert_eq!(deltas, 0, "no delta comes out after the cancel");
    assert_eq!(
        labels(after).get(..3).unwrap_or_default(),
        ["msg:b:b head", "call:b_1", "res:b_1"]
    );
}

/// Each event with the path of its source, joined with `/`. The markers are
/// left out.
pub fn with_paths(events: &[AgentEvent]) -> Vec<(String, AgentEvent)> {
    let mut tracker = BranchTracker::new();
    let mut out = Vec::new();
    for ev in events {
        if !tracker.observe(ev) {
            out.push((tracker.path().join("/"), ev.clone()));
        }
    }
    out
}

/// The number of markers.
pub fn marker_count(events: &[AgentEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, AgentEvent::BranchChanged { .. }))
        .count()
}

/// The text of a delta or of a message.
pub fn text_of(ev: &AgentEvent) -> Option<String> {
    match ev {
        AgentEvent::TokenDelta { text } | AgentEvent::ReasoningDelta { text } => Some(text.clone()),
        AgentEvent::MessageOutput {
            item: Item::AssistantMessage { content, .. },
        } => Some(
            content
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    }
}

/// Each delta and each message of a branch starts with the path of its source.
/// The JSON answer of a workflow agent names no branch, so it is left out.
pub fn assert_texts_start_with_their_path(events: &[AgentEvent]) {
    let mut checked = 0;
    for (path, ev) in with_paths(events) {
        let Some(text) = text_of(&ev).filter(|t| !t.starts_with('{')) else {
            continue;
        };
        checked += 1;
        assert!(!path.is_empty(), "{text:?} has the empty path");
        assert!(text.starts_with(&path), "{text:?} has the path {path:?}");
    }
    assert!(checked > 0, "no text: {events:#?}");
}

/// The events with the path `path`, in a form that a test can compare.
pub fn at_path(events: &[AgentEvent], path: &str) -> Vec<String> {
    with_paths(events)
        .iter()
        .filter(|(p, _)| p == path)
        .map(|(_, e)| format!("{e:?}"))
        .collect()
}

/// The events of `agent` when it runs alone, as a branch or a node
/// gives them: `AgentUpdated` first, no `RunStarted` and no `RunCompleted`.
pub async fn as_a_branch(agent: &dyn Agent<()>) -> Vec<String> {
    let first = AgentEvent::AgentUpdated {
        agent: agent.name().to_owned(),
    };
    let events = run_all(agent, RunContext::ephemeral(())).await;
    assert!(matches!(events[0], AgentEvent::RunStarted { .. }));
    assert!(matches!(
        events.last(),
        Some(AgentEvent::RunCompleted { .. })
    ));
    std::iter::once(&first)
        .chain(&events[1..events.len() - 1])
        .map(|e| format!("{e:?}"))
        .collect()
}

pub fn stream_text(chunks: &[String]) -> Vec<ModelEvent> {
    chunks
        .iter()
        .map(|text| ModelEvent::TokenDelta { text: text.clone() })
        .collect()
}

pub fn usage_then_finish(reason: FinishReason) -> [ModelEvent; 2] {
    [
        ModelEvent::Usage {
            input_tokens: 1,
            output_tokens: 0,
            cached_input_tokens: None,
            cache_creation_input_tokens: None,
            reasoning_tokens: None,
        },
        ModelEvent::Finish { reason },
    ]
}

/// A model turn that streams `<owner> one` and `<owner> two`.
pub fn text_turn(owner: &str) -> Vec<ModelEvent> {
    let mut turn = stream_text(&[format!("{owner} one"), format!("{owner} two")]);
    turn.extend(usage_then_finish(FinishReason::Stop));
    turn
}

/// A model turn that streams text and a call of `tool`.
pub fn call_turn(owner: &str, tool: &str) -> Vec<ModelEvent> {
    let mut turn = stream_text(&[format!("{owner} let me"), format!("{owner} look")]);
    turn.push(ModelEvent::ToolCallDelta {
        call_id: "call-1".to_owned(),
        name: Some(tool.to_owned()),
        args_delta: "{}".to_owned(),
    });
    turn.extend(usage_then_finish(FinishReason::ToolCalls));
    turn
}

/// An agent with one tool round and then a text. Each text starts with `name`.
pub fn agent_with_a_tool_round(name: &str) -> LlmAgent<(), MockModel> {
    LlmAgent::builder::<()>()
        .name(name)
        .shared_model(MockModel::with_scripts(vec![
            call_turn(name, "look"),
            text_turn(name),
        ]))
        .shared_tool(MockTool::new("look", json!({"ok": true})) as Arc<dyn Tool<()>>)
        .build()
}

pub fn text_agent(name: &str, turns: usize) -> LlmAgent<(), MockModel> {
    LlmAgent::builder::<()>()
        .name(name)
        .shared_model(MockModel::with_scripts(vec![text_turn(name); turns]))
        .build()
}

/// A branch that gives 20 deltas and no terminal event.
pub fn twenty_deltas(name: &'static str) -> Script {
    let delta = AgentEvent::TokenDelta {
        text: format!("{name} x"),
    };
    Script::new(name, vec![Step::Emit(vec![delta; 20])])
}

/// The consumer fires the token when it gets marker 6. `agent` runs two
/// `twenty_deltas` branches: markers 1 and 2 come before an `AgentUpdated`,
/// and the others come before a delta.
pub async fn assert_no_delta_after_a_cancel_on_a_marker(agent: &dyn Agent<()>) {
    let token = CancellationToken::new();
    let mut stream = agent
        .run(
            RunContext::ephemeral(()).with_cancel(token.clone()),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap();

    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev);
        if marker_count(&events) == 6 {
            token.cancel();
        }
    }

    let cancel_at = events
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, AgentEvent::BranchChanged { .. }))
        .nth(5)
        .map(|(i, _)| i)
        .expect("six markers");
    assert!(events[..cancel_at].iter().any(is_delta), "{events:#?}");
    assert!(
        !events[cancel_at..].iter().any(is_delta),
        "a delta comes after the cancel: {:#?}",
        &events[cancel_at..]
    );
}

/// Two agents with an open round when the cancel comes. `s` acts as a nested
/// agent: it opens a round at its inner path `a` and never closes it, so the
/// agent that merges `s` must do it. `o` is for the branch `a` of a real nested
/// agent. Its round waits in the queue, because `s` holds the outer floor. So
/// both rounds end in the flush.
pub fn two_cut_rounds() -> [Script; 2] {
    let (open, gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut events = vec![AgentEvent::BranchChanged {
        path: vec!["a".to_owned()],
    }];
    events.extend(open_round("s"));
    let s = Script::new(
        "s",
        vec![
            Step::Emit(events),
            Step::Signal(open.clone()),
            Step::Wait(gate.clone()),
            Step::Cancel,
            Step::Hang,
        ],
    );
    let o = Script::new(
        "o",
        vec![
            Step::Wait(open),
            Step::Emit(open_round("o")),
            Step::Signal(gate),
            Step::Hang,
        ],
    );
    [s, o]
}

/// Each event of `two_cut_rounds` has its path, the synthetic results too.
pub fn assert_cut_rounds_have_their_paths(events: &[AgentEvent]) {
    let got: Vec<(String, String)> = with_paths(events)
        .into_iter()
        .filter_map(|(path, ev)| Some((path, labels(&[ev]).pop()?)))
        .collect();
    let want = [
        ("s/a", "msg:s:s head"),
        ("s/a", "call:s_1"),
        ("s/a", "call:s_2"),
        ("s/a", "cancelled:s_1"),
        ("s/a", "cancelled:s_2"),
        ("o/a", "msg:o:o head"),
        ("o/a", "call:o_1"),
        ("o/a", "call:o_2"),
        ("o/a", "cancelled:o_1"),
        ("o/a", "cancelled:o_2"),
    ]
    .map(|(path, label)| (path.to_owned(), label.to_owned()));
    assert_eq!(got, want);
}

/// The events of a custom merge that follows the example of
/// `AgentEvent::BranchChanged`. Its child `x` leaves the call `c` open and fails.
/// The merge then returns to its own path and sends its `RunFailed`.
pub fn merge_with_a_failed_child() -> MockAgent<()> {
    let at = |path: &[&str]| AgentEvent::BranchChanged {
        path: path.iter().map(|key| (*key).to_owned()).collect(),
    };
    let events = vec![
        AgentEvent::RunStarted {
            agent: "a".to_owned(),
        },
        at(&["x"]),
        call_ev("c"),
        at(&[]),
        AgentEvent::RunFailed {
            error: "x: boom".to_owned(),
        },
    ];
    MockAgent::new("a", move |_| events.clone())
}

/// The call of `merge_with_a_failed_child` and its synthetic result have the path of
/// `x`. The markers around the result that change nothing for the consumer stay out.
pub fn assert_the_open_call_closes_at_its_path(events: &[AgentEvent]) {
    let got: Vec<(String, String)> = with_paths(events)
        .into_iter()
        .filter_map(|(path, ev)| Some((path, labels(&[ev]).pop()?)))
        .collect();
    let want = [("a/x", "call:c"), ("a/x", "cancelled:c")]
        .map(|(path, label)| (path.to_owned(), label.to_owned()));
    assert_eq!(got, want);
    assert_eq!(
        marker_count(events),
        3,
        "the markers of `a`, `a/x` and the empty path: {events:#?}"
    );
}
