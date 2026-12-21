//! A `ParallelAgent` under a cancel and a timeout through `TokioRunner`
//! (SMA-979). Branch `a` starts a tool round whose tools never return. Branch
//! `b` can only answer after `a`'s tool started, so `b`'s message arrives
//! while `a` holds the floor and waits in the queue. The stored session must
//! keep each round together: `a`'s round is closed with synthetic results,
//! and `b`'s message comes after it.

#[path = "common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::{stream, StreamExt};
use paigasus_helikon_core::{
    AgentEvent, AgentInput, CancellationToken, ContentPart, FinishReason, Hook, HookDecision,
    HookEvent, HookRegistry, LlmAgent, MemorySession, Model, ModelCapabilities, ModelError,
    ModelEvent, ModelRequest, ParallelAgent, RunConfig, RunContext, RunError, RunInterrupt, Runner,
    Session, SessionEvent, Tool, ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_tokio::TokioRunner;
use tokio::sync::Notify;

use common::{text_agent, MockModel};

const CANCELLED: &str = "tool call did not complete (run cancelled/timed out)";
const LIMIT: Duration = Duration::from_secs(10);
const DEADLINE: Duration = Duration::from_millis(200);

/// The labels stored for spec 16 and 17.
const EXPECTED: [&str; 6] = [
    "msg:a:a-head",
    "call:a_1",
    "call:a_2",
    "res:a_1:cancel",
    "res:a_2:cancel",
    "msg:b:b-text",
];

/// The `a1` round of the nested tests, closed with synthetic results.
const A1_ROUND: [&str; 5] = [
    "msg:a1:a1-head",
    "call:a1_1",
    "call:a1_2",
    "res:a1_1:cancel",
    "res:a1_2:cancel",
];

/// A tool (name `"hang"`) that sends a signal when it starts, then never
/// returns. It ignores its token.
struct SignalThenHang {
    started: Arc<Notify>,
    schema: serde_json::Value,
}

impl SignalThenHang {
    fn new(started: Arc<Notify>) -> Arc<Self> {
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

/// A model that waits for the gate, then returns its one script.
///
/// After it wakes, it sends the signal on to the next waiter. So two gated
/// models on one gate both wake, also when the tool signals before they wait
/// (`notify_one` keeps only one permit).
struct GatedModel {
    gate: Arc<Notify>,
    script: std::sync::Mutex<Option<Vec<ModelEvent>>>,
}

impl GatedModel {
    fn new(gate: Arc<Notify>, script: Vec<ModelEvent>) -> Arc<Self> {
        Arc::new(Self {
            gate,
            script: std::sync::Mutex::new(Some(script)),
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
        self.gate.notified().await;
        self.gate.notify_one();
        let script = self
            .script
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| ModelError::Other(anyhow::anyhow!("no more scripted responses")))?;
        Ok(Box::pin(stream::iter(script.into_iter().map(Ok))))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// On `OnSubagentStop` for `target`: record it and send the notice.
struct NoticeOnStop {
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

/// A branch that starts a round of two `hang` calls and never ends it.
fn hanging_agent(
    name: &str,
    head: &str,
    ids: [&str; 2],
    started: &Arc<Notify>,
) -> LlmAgent<(), MockModel> {
    let call = |id: &str| ModelEvent::ToolCallDelta {
        call_id: id.into(),
        name: Some("hang".into()),
        args_delta: "{}".into(),
    };
    let model = MockModel::with_scripts(vec![vec![
        ModelEvent::TokenDelta { text: head.into() },
        call(ids[0]),
        call(ids[1]),
        ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]]);
    let mut agent = text_agent(
        model,
        vec![SignalThenHang::new(started.clone()) as Arc<dyn Tool<()>>],
    );
    agent.name = name.into();
    agent
}

/// A text branch whose model answers only after the gate opens.
fn gated_agent(name: &str, text: &str, gate: &Arc<Notify>) -> LlmAgent<(), GatedModel> {
    let model = GatedModel::new(
        gate.clone(),
        vec![
            ModelEvent::TokenDelta { text: text.into() },
            ModelEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    );
    let mut agent = text_agent(model, Vec::new());
    agent.name = name.into();
    agent
}

/// The test fixture: the session, the caller token, the notices, and the run
/// context with the `NoticeOnStop("b")` and `NoticeOnStop("a2")` hooks.
struct Fixture {
    session: Arc<MemorySession>,
    caller: CancellationToken,
    notice: Arc<Notify>,
    seen: Arc<AtomicBool>,
    notice_a2: Arc<Notify>,
    seen_a2: Arc<AtomicBool>,
    /// The canceller also waits for `a2` to stop (the nested tests).
    wait_a2: bool,
}

impl Fixture {
    fn new() -> Self {
        Self {
            session: Arc::new(MemorySession::new()),
            caller: CancellationToken::new(),
            notice: Arc::new(Notify::new()),
            seen: Arc::new(AtomicBool::new(false)),
            notice_a2: Arc::new(Notify::new()),
            seen_a2: Arc::new(AtomicBool::new(false)),
            wait_a2: false,
        }
    }

    /// The fixture of the nested tests: the canceller waits for `b` and `a2`.
    fn nested() -> Self {
        Self {
            wait_a2: true,
            ..Self::new()
        }
    }

    fn ctx(&self) -> RunContext<()> {
        let mut registry = HookRegistry::new();
        registry.push(Arc::new(NoticeOnStop {
            target: "b".into(),
            notice: self.notice.clone(),
            seen: self.seen.clone(),
        }) as Arc<dyn Hook<()>>);
        registry.push(Arc::new(NoticeOnStop {
            target: "a2".into(),
            notice: self.notice_a2.clone(),
            seen: self.seen_a2.clone(),
        }) as Arc<dyn Hook<()>>);
        RunContext::ephemeral(())
            .with_session(self.session.clone() as Arc<dyn Session>)
            .with_hooks(registry)
            .with_cancel(self.caller.clone())
    }

    /// Fires the caller token after the hook saw `b` stop, and also `a2` in
    /// the nested tests.
    async fn cancel_after_notice(&self) {
        self.notice.notified().await;
        if self.wait_a2 {
            self.notice_a2.notified().await;
        }
        self.caller.cancel();
    }

    async fn labels(&self) -> Vec<String> {
        rounds(&self.session.events(None).await.unwrap())
    }
}

/// The parallel agent of spec 16 and 17: branch `a` hangs in its tool round,
/// branch `b` answers after `a`'s tool started.
fn flat_parallel() -> ParallelAgent<()> {
    let gate = Arc::new(Notify::new());
    ParallelAgent::new("par", "")
        .branch("a", hanging_agent("a", "a-head", ["a_1", "a_2"], &gate))
        .branch("b", gated_agent("b", "b-text", &gate))
}

/// The parallel agent of spec 18: branch `a` is an inner `ParallelAgent` with
/// the hanging `a1` and the gated `a2`; branch `b` is as in `flat_parallel`.
fn nested_parallel() -> ParallelAgent<()> {
    let gate = Arc::new(Notify::new());
    let inner = ParallelAgent::new("inner", "")
        .branch(
            "a1",
            hanging_agent("a1", "a1-head", ["a1_1", "a1_2"], &gate),
        )
        .branch("a2", gated_agent("a2", "a2-text", &gate));
    ParallelAgent::new("par", "")
        .branch("a", inner)
        .branch("b", gated_agent("b", "b-text", &gate))
}

/// Labels for the stored `AssistantMessage`, `ToolCalled` and `ToolReturned`
/// events: `msg:<agent>:<text>`, `call:<id>`, and `res:<id>` or
/// `res:<id>:cancel`.
fn rounds(events: &[SessionEvent]) -> Vec<String> {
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

/// Spec 18 assertions: the `a1` round is one closed block with no label of
/// another owner inside, and the messages of `a2` and `b` are stored.
fn assert_nested_rounds(labels: &[String]) {
    let round: Vec<String> = A1_ROUND.iter().map(|s| (*s).to_owned()).collect();
    assert!(
        labels.windows(round.len()).any(|w| w == round.as_slice()),
        "the a1 round must be closed directly after its calls, with nothing in between: {labels:?}"
    );
    for msg in ["msg:a2:a2-text", "msg:b:b-text"] {
        assert_eq!(
            labels.iter().filter(|l| *l == msg).count(),
            1,
            "{msg} must be stored once: {labels:?}"
        );
    }
    assert_eq!(labels.len(), 7, "no other label is stored: {labels:?}");
}

/// The error text of the last event, which must be a `RunFailed`.
fn last_failure(events: &[AgentEvent]) -> &str {
    match events.last() {
        Some(AgentEvent::RunFailed { error }) => error,
        other => panic!("the last event must be RunFailed, got {other:?} in {events:?}"),
    }
}

fn interrupt_text(i: RunInterrupt) -> String {
    match i.terminal_event() {
        AgentEvent::RunFailed { error } => error,
        other => panic!("terminal_event must be RunFailed, got {other:?}"),
    }
}

async fn run_with_cancel(agent: &ParallelAgent<()>, fx: &Fixture) -> Result<(), RunError> {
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

async fn streamed_with_cancel(agent: &ParallelAgent<()>, fx: &Fixture) -> Vec<AgentEvent> {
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

async fn run_with_timeout(agent: &ParallelAgent<()>, fx: &Fixture) -> Result<(), RunError> {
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

async fn streamed_with_timeout(agent: &ParallelAgent<()>, fx: &Fixture) -> Vec<AgentEvent> {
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stores_the_sibling_round_and_closes_the_open_round() {
    let fx = Fixture::new();
    let res = run_with_cancel(&flat_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(fx.labels().await, EXPECTED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stores_the_sibling_round_and_closes_the_open_round_streamed() {
    let fx = Fixture::new();
    let events = streamed_with_cancel(&flat_parallel(), &fx).await;
    assert_eq!(last_failure(&events), "run cancelled");
    assert_eq!(fx.labels().await, EXPECTED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_stores_the_sibling_round_and_closes_the_open_round() {
    let fx = Fixture::new();
    let res = run_with_timeout(&flat_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    assert!(
        fx.seen.load(Ordering::SeqCst),
        "b must stop before the deadline"
    );
    assert_eq!(fx.labels().await, EXPECTED);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_stores_the_sibling_round_and_closes_the_open_round_streamed() {
    let fx = Fixture::new();
    let events = streamed_with_timeout(&flat_parallel(), &fx).await;
    assert_eq!(
        last_failure(&events),
        interrupt_text(RunInterrupt::TimedOut)
    );
    assert!(
        fx.seen.load(Ordering::SeqCst),
        "b must stop before the deadline"
    );
    assert_eq!(fx.labels().await, EXPECTED);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_parallel_cancel_keeps_every_round_together() {
    let fx = Fixture::nested();
    let res = run_with_cancel(&nested_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_nested_rounds(&fx.labels().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_parallel_timeout_keeps_every_round_together() {
    let fx = Fixture::nested();
    let res = run_with_timeout(&nested_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    assert!(
        fx.seen.load(Ordering::SeqCst),
        "b must stop before the deadline"
    );
    assert!(
        fx.seen_a2.load(Ordering::SeqCst),
        "a2 must stop before the deadline"
    );
    assert_nested_rounds(&fx.labels().await);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}
