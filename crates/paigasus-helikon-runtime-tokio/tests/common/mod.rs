//! Shared mocks for TokioRunner integration tests.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::{stream, StreamExt};

use paigasus_helikon_core::{
    Agent, AgentEvent, AgentInput, CancellationToken, ContentPart, ConversationSnapshot,
    FinishReason, Hook, HookDecision, HookEvent, HookRegistry, Instructions, LlmAgent,
    MemorySession, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest, ModelSettings,
    RunConfig, RunContext, RunError, RunInterrupt, Runner, SequenceId, Session, SessionError,
    SessionEvent, Tool, ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_tokio::TokioRunner;
use tokio::sync::Notify;

/// Scripted model: one `Vec<ModelEvent>` per `invoke`; empty queue => error.
pub struct MockModel {
    scripts: Mutex<VecDeque<Vec<ModelEvent>>>,
}

impl MockModel {
    pub fn with_scripts(scripts: Vec<Vec<ModelEvent>>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(VecDeque::from(scripts)),
        })
    }

    /// One quick assistant turn: "hi" then stop.
    pub fn quick_hi() -> Arc<Self> {
        Self::with_scripts(vec![vec![
            ModelEvent::TokenDelta { text: "hi".into() },
            ModelEvent::Finish {
                reason: paigasus_helikon_core::FinishReason::Stop,
            },
        ]])
    }
}

#[async_trait]
impl Model for MockModel {
    async fn invoke(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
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

/// A model whose response stream never completes — for cancellation/timeout.
pub struct PendingModel;

#[async_trait]
impl Model for PendingModel {
    async fn invoke(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        Ok(Box::pin(stream::pending::<Result<ModelEvent, ModelError>>()))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// On `OnRunComplete`: cancel the run from inside the hook, then suspend. The
/// agent yields the terminal event BEFORE firing `OnRunComplete`, so this
/// deterministically reproduces the "terminal already out, cancel fires during
/// the post-terminal hook await" window (SMA-421) in a single synchronous poll —
/// no sleeps, no timing races. The suspended hook is dropped when the cancel
/// tears down the agent stream.
pub struct CancelOnRunCompleteHook;

#[async_trait]
impl<Ctx> Hook<Ctx> for CancelOnRunCompleteHook
where
    Ctx: Send + Sync + 'static,
{
    async fn on_event(&self, ctx: &RunContext<Ctx>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::OnRunComplete) {
            ctx.cancel().cancel();
            // Suspend until the cancel tears down the stream; the `Allow` below is
            // unreachable on this branch.
            std::future::pending::<()>().await;
        }
        HookDecision::Allow
    }
}

/// Barrier-synced tool: N instances on a `Barrier::new(N)` deadlock unless
/// they run concurrently.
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
            description: format!("barrier tool {name}"),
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

/// Session that counts `append` calls — lets tests assert `finalize` ran.
#[derive(Default)]
pub struct CountingSession {
    appends: AtomicUsize,
}

impl CountingSession {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn append_count(&self) -> usize {
        self.appends.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Session for CountingSession {
    async fn append(&self, _events: &[SessionEvent]) -> Result<(), SessionError> {
        self.appends.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn events(&self, _since: Option<SequenceId>) -> Result<Vec<SessionEvent>, SessionError> {
        Ok(Vec::new())
    }
    async fn snapshot(&self) -> Result<ConversationSnapshot, SessionError> {
        Ok(ConversationSnapshot::default())
    }
}

/// No-op session.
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

pub fn noop_run_context() -> RunContext<()> {
    RunContext::ephemeral(()).with_session(Arc::new(NoopSession))
}

pub fn run_context_with_cancel(cancel: CancellationToken) -> RunContext<()> {
    RunContext::ephemeral(())
        .with_session(Arc::new(NoopSession))
        .with_cancel(cancel)
}

pub fn run_context_with_cancel_and_hooks(
    cancel: CancellationToken,
    hooks: Vec<Arc<dyn Hook<()>>>,
) -> RunContext<()> {
    let mut registry = HookRegistry::new();
    for h in hooks {
        registry.push(h);
    }
    RunContext::ephemeral(())
        .with_session(Arc::new(NoopSession))
        .with_hooks(registry)
        .with_cancel(cancel)
}

pub fn run_context_with_session(session: Arc<dyn Session>) -> RunContext<()> {
    RunContext::ephemeral(()).with_session(session)
}

pub fn run_context_with_session_and_cancel(
    session: Arc<dyn Session>,
    cancel: CancellationToken,
) -> RunContext<()> {
    RunContext::ephemeral(())
        .with_session(session)
        .with_cancel(cancel)
}

/// Build an `LlmAgent<(), M>` with the given model and tools.
pub fn text_agent<M: Model + 'static>(
    model: Arc<M>,
    tools: Vec<Arc<dyn Tool<()>>>,
) -> LlmAgent<(), M> {
    LlmAgent::<(), _> {
        name: "test".into(),
        description: "test agent".into(),
        instructions: Arc::new("") as Arc<dyn Instructions<()>>,
        model,
        tools,
        handoffs: Vec::new(),
        output_type: None,
        input_guardrails: Vec::new(),
        output_guardrails: Vec::new(),
        hooks: Vec::new(),
        model_settings: ModelSettings::new(),
        config: RunConfig::default(),
        _output: std::marker::PhantomData,
    }
}

/// One step of a `CancelScriptModel` turn.
pub enum Step {
    /// Yield this event, unless the token already fired.
    Emit(ModelEvent),
    /// Fire the run token. Later steps see a fired token.
    Cancel,
    /// Yield this error.
    Fail(ModelError),
}

/// A model that obeys its token: before each step it checks the token and
/// ends the stream (no `Finish`) when the token fired. One script per
/// `invoke`; every `invoke` increments `calls`.
pub struct CancelScriptModel {
    scripts: Mutex<VecDeque<Vec<Step>>>,
    token: CancellationToken,
    calls: AtomicUsize,
    invoke_error: Mutex<Option<ModelError>>,
}

impl CancelScriptModel {
    pub fn new(token: CancellationToken, scripts: Vec<Vec<Step>>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(VecDeque::from(scripts)),
            token,
            calls: AtomicUsize::new(0),
            invoke_error: Mutex::new(None),
        })
    }

    /// `invoke` fires the token, then returns `Err(e)`.
    pub fn invoke_error_after_cancel(token: CancellationToken, e: ModelError) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(VecDeque::new()),
            token,
            calls: AtomicUsize::new(0),
            invoke_error: Mutex::new(Some(e)),
        })
    }

    /// The number of `invoke` calls so far.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Model for CancelScriptModel {
    async fn invoke(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = self.invoke_error.lock().unwrap().take() {
            self.token.cancel();
            return Err(e);
        }
        let script = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ModelError::Other(anyhow::anyhow!("no more scripted responses")))?;
        let token = self.token.clone();
        Ok(Box::pin(async_stream::stream! {
            for step in script {
                match step {
                    Step::Emit(ev) => {
                        if token.is_cancelled() {
                            return;
                        }
                        yield Ok(ev);
                    }
                    Step::Cancel => token.cancel(),
                    Step::Fail(e) => yield Err(e),
                }
            }
        }))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// The text of a synthetic result of an open call.
pub const CANCELLED: &str = "tool call did not complete (run cancelled/timed out)";
/// The longest time that a cancel or timeout test can run.
pub const LIMIT: Duration = Duration::from_secs(10);
/// The run timeout of the timeout tests.
pub const DEADLINE: Duration = Duration::from_millis(200);

/// A tool (name `"hang"`) that sends a signal when it starts, then never
/// returns. It ignores its token.
pub struct SignalThenHang {
    started: Arc<Notify>,
    schema: serde_json::Value,
}

impl SignalThenHang {
    pub fn new(started: Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            started,
            schema: serde_json::json!({"type": "object"}),
        })
    }
}

#[async_trait]
impl Tool<()> for SignalThenHang {
    fn name(&self) -> &str {
        "hang"
    }
    fn description(&self) -> &str {
        "sends a signal, then never returns"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.started.notify_one();
        std::future::pending::<()>().await;
        unreachable!("the hang tool never returns")
    }
}

/// A model that returns one script per call. Only the first call waits for
/// the gate.
///
/// After it wakes, it sends the signal on to the next waiter. So two gated
/// models on one gate both wake, also when the tool signals before they wait
/// (`notify_one` keeps only one permit).
pub struct GatedModel {
    gate: Arc<Notify>,
    scripts: Mutex<VecDeque<Vec<ModelEvent>>>,
    waited: AtomicBool,
}

impl GatedModel {
    pub fn new(gate: Arc<Notify>, scripts: Vec<Vec<ModelEvent>>) -> Arc<Self> {
        Arc::new(Self {
            gate,
            scripts: Mutex::new(VecDeque::from(scripts)),
            waited: AtomicBool::new(false),
        })
    }
}

#[async_trait]
impl Model for GatedModel {
    async fn invoke(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        if !self.waited.swap(true, Ordering::SeqCst) {
            self.gate.notified().await;
            self.gate.notify_one();
        }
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

/// On `OnSubagentStop` for `target`: record it and send the notice.
#[derive(Clone)]
pub struct NoticeOnStop {
    target: String,
    notice: Arc<Notify>,
    seen: Arc<AtomicBool>,
}

#[async_trait]
impl Hook<()> for NoticeOnStop {
    async fn on_event(&self, _ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if let HookEvent::OnSubagentStop { agent } = event {
            if *agent == self.target {
                self.seen.store(true, Ordering::SeqCst);
                self.notice.notify_one();
            }
        }
        HookDecision::Allow
    }
}

/// The fixture of a cancel or timeout test: the session, the caller token, and
/// one `NoticeOnStop` hook for each target agent. The canceller waits for all
/// targets.
pub struct Fixture {
    pub session: Arc<MemorySession>,
    pub caller: CancellationToken,
    notices: Vec<NoticeOnStop>,
}

impl Fixture {
    pub fn new(targets: &[&str]) -> Self {
        Self {
            session: Arc::new(MemorySession::new()),
            caller: CancellationToken::new(),
            notices: targets
                .iter()
                .map(|target| NoticeOnStop {
                    target: (*target).to_owned(),
                    notice: Arc::new(Notify::new()),
                    seen: Arc::new(AtomicBool::new(false)),
                })
                .collect(),
        }
    }

    pub fn ctx(&self) -> RunContext<()> {
        let mut registry = HookRegistry::new();
        for notice in &self.notices {
            registry.push(Arc::new(notice.clone()) as Arc<dyn Hook<()>>);
        }
        RunContext::ephemeral(())
            .with_session(self.session.clone() as Arc<dyn Session>)
            .with_hooks(registry)
            .with_cancel(self.caller.clone())
    }

    /// Fires the caller token after the hooks saw each target stop.
    pub async fn cancel_after_notice(&self) {
        for notice in &self.notices {
            notice.notice.notified().await;
        }
        self.caller.cancel();
    }

    /// `true` if the target agent stopped.
    pub fn seen(&self, target: &str) -> bool {
        self.notices
            .iter()
            .find(|n| n.target == target)
            .expect("the target has a hook")
            .seen
            .load(Ordering::SeqCst)
    }

    pub async fn labels(&self) -> Vec<String> {
        rounds(&self.session.events(None).await.unwrap())
    }
}

/// The script of a model that starts a round of two `hang` calls.
fn hanging_round(head: &str, ids: [&str; 2]) -> Vec<Vec<ModelEvent>> {
    let call = |id: &str| ModelEvent::ToolCallDelta {
        call_id: id.into(),
        name: Some("hang".into()),
        args_delta: "{}".into(),
    };
    vec![vec![
        ModelEvent::TokenDelta { text: head.into() },
        call(ids[0]),
        call(ids[1]),
        ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]]
}

/// The agent `name` with `model` and the `hang` tool.
fn with_hang_tool<M: Model + 'static>(
    name: &str,
    model: Arc<M>,
    started: &Arc<Notify>,
) -> LlmAgent<(), M> {
    let mut agent = text_agent(
        model,
        vec![SignalThenHang::new(started.clone()) as Arc<dyn Tool<()>>],
    );
    agent.name = name.into();
    agent
}

/// A branch that starts a round of two `hang` calls and never ends it.
pub fn hanging_agent(
    name: &str,
    head: &str,
    ids: [&str; 2],
    started: &Arc<Notify>,
) -> LlmAgent<(), MockModel> {
    let model = MockModel::with_scripts(hanging_round(head, ids));
    with_hang_tool(name, model, started)
}

/// As `hanging_agent`, but the model answers only after the gate opens.
pub fn gated_hanging_agent(
    name: &str,
    head: &str,
    ids: [&str; 2],
    gate: &Arc<Notify>,
    started: &Arc<Notify>,
) -> LlmAgent<(), GatedModel> {
    let model = GatedModel::new(gate.clone(), hanging_round(head, ids));
    with_hang_tool(name, model, started)
}

/// A text branch whose model answers only after the gate opens.
pub fn gated_agent(name: &str, text: &str, gate: &Arc<Notify>) -> LlmAgent<(), GatedModel> {
    let model = GatedModel::new(
        gate.clone(),
        vec![vec![
            ModelEvent::TokenDelta { text: text.into() },
            ModelEvent::Finish {
                reason: FinishReason::Stop,
            },
        ]],
    );
    let mut agent = text_agent(model, Vec::new());
    agent.name = name.into();
    agent
}

/// A tool (name `"ok"`) that returns at once.
pub struct ReturnAtOnce {
    schema: serde_json::Value,
}

impl ReturnAtOnce {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            schema: serde_json::json!({"type": "object"}),
        })
    }
}

#[async_trait]
impl Tool<()> for ReturnAtOnce {
    fn name(&self) -> &str {
        "ok"
    }
    fn description(&self) -> &str {
        "returns at once"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(serde_json::json!({"ok": true})))
    }
}

/// Agent `b`: after the gate opens, one tool round (`b-head`, call `b_1`), then
/// the answer `b-text`. `leading` is the number of reasoning deltas `r` before
/// `b-head`.
pub fn gated_round_agent(gate: &Arc<Notify>, leading: usize) -> LlmAgent<(), GatedModel> {
    let mut round = vec![ModelEvent::ReasoningDelta { text: "r".into() }; leading];
    round.extend([
        ModelEvent::TokenDelta {
            text: "b-head".into(),
        },
        ModelEvent::ToolCallDelta {
            call_id: "b_1".into(),
            name: Some("ok".into()),
            args_delta: "{}".into(),
        },
        ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]);
    let model = GatedModel::new(
        gate.clone(),
        vec![
            round,
            vec![
                ModelEvent::TokenDelta {
                    text: "b-text".into(),
                },
                ModelEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ],
        ],
    );
    let mut agent = text_agent(model, vec![ReturnAtOnce::new() as Arc<dyn Tool<()>>]);
    agent.name = "b".into();
    agent
}

/// Labels for the stored `AssistantMessage`, `ToolCalled` and `ToolReturned`
/// events: `msg:<agent>:<text>`, `call:<id>`, and `res:<id>` or
/// `res:<id>:cancel`.
pub fn rounds(events: &[SessionEvent]) -> Vec<String> {
    let text = |content: &[ContentPart]| {
        content
            .iter()
            .filter_map(|p| match p {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>()
    };
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::AssistantMessage { content, agent, .. } => {
                Some(format!("msg:{agent}:{}", text(content)))
            }
            SessionEvent::ToolCalled { call_id, .. } => Some(format!("call:{call_id}")),
            SessionEvent::ToolReturned {
                call_id, content, ..
            } => {
                if text(content) == CANCELLED {
                    Some(format!("res:{call_id}:cancel"))
                } else {
                    Some(format!("res:{call_id}"))
                }
            }
            _ => None,
        })
        .collect()
}

/// The error text of the last event, which must be a `RunFailed`.
pub fn last_failure(events: &[AgentEvent]) -> &str {
    match events.last() {
        Some(AgentEvent::RunFailed { error }) => error,
        other => panic!("the last event must be RunFailed, got {other:?} in {events:?}"),
    }
}

pub fn interrupt_text(i: RunInterrupt) -> String {
    match i.terminal_event() {
        AgentEvent::RunFailed { error } => error,
        other => panic!("terminal_event must be RunFailed, got {other:?}"),
    }
}

pub async fn run_with_cancel(agent: &dyn Agent<()>, fx: &Fixture) -> Result<(), RunError> {
    let (res, ()) = tokio::time::timeout(LIMIT, async {
        tokio::join!(
            TokioRunner.run(
                agent,
                fx.ctx(),
                AgentInput::from_user_text("go"),
                RunConfig::default(),
            ),
            fx.cancel_after_notice(),
        )
    })
    .await
    .expect("the run must end");
    res.map(|_| ())
}

pub async fn streamed_with_cancel(agent: &dyn Agent<()>, fx: &Fixture) -> Vec<AgentEvent> {
    let (events, ()) = tokio::time::timeout(LIMIT, async {
        tokio::join!(
            async {
                let rs = TokioRunner
                    .run_streamed(
                        agent,
                        fx.ctx(),
                        AgentInput::from_user_text("go"),
                        RunConfig::default(),
                    )
                    .await
                    .expect("the stream must start");
                rs.events.collect::<Vec<_>>().await
            },
            fx.cancel_after_notice(),
        )
    })
    .await
    .expect("the run must end");
    events
}

pub async fn run_with_timeout(agent: &dyn Agent<()>, fx: &Fixture) -> Result<(), RunError> {
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            agent,
            fx.ctx(),
            AgentInput::from_user_text("go"),
            RunConfig::new().with_timeout(DEADLINE),
        ),
    )
    .await
    .expect("the run must end");
    res.map(|_| ())
}

pub async fn streamed_with_timeout(agent: &dyn Agent<()>, fx: &Fixture) -> Vec<AgentEvent> {
    tokio::time::timeout(LIMIT, async {
        let rs = TokioRunner
            .run_streamed(
                agent,
                fx.ctx(),
                AgentInput::from_user_text("go"),
                RunConfig::new().with_timeout(DEADLINE),
            )
            .await
            .expect("the stream must start");
        rs.events.collect::<Vec<_>>().await
    })
    .await
    .expect("the run must end")
}
