//! The deadline fires the agent's token, and the events that are ready at once
//! after a deadline or a cancel are kept (SMA-979).

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, CancellationToken, ContentPart, FinishReason, Hook,
    HookDecision, HookEvent, Item, MemorySession, ModelEvent, RunConfig, RunContext, RunError,
    Runner, Session, SessionEvent, StopReason, TokenUsage, Tool, ToolContext, ToolError,
    ToolOutput,
};
use paigasus_helikon_runtime_tokio::TokioRunner;

use common::{
    run_context_with_cancel_and_hooks, run_context_with_session_and_cancel, text_agent, MockModel,
    PendingModel,
};

const CANCELLED: &str = "tool call did not complete (run cancelled/timed out)";
const LIMIT: Duration = Duration::from_secs(5);
const DEADLINE: Duration = Duration::from_millis(50);

/// A tool that waits for its cancel token, then returns a real result.
struct TokenAwareTool {
    schema: serde_json::Value,
}

impl TokenAwareTool {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            schema: serde_json::json!({"type": "object"}),
        })
    }
}

#[async_trait]
impl Tool<()> for TokenAwareTool {
    fn name(&self) -> &str {
        "wait"
    }
    fn description(&self) -> &str {
        "waits for the cancel token"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        ctx.cancel().cancelled().await;
        Ok(ToolOutput::new(serde_json::json!({"stopped": "by token"})))
    }
}

/// An agent that waits for its token, then yields a message and
/// `RunCompleted` with no other wait.
struct LateTerminalAgent;

#[async_trait]
impl Agent<()> for LateTerminalAgent {
    fn name(&self) -> &str {
        "late"
    }
    fn description(&self) -> &str {
        "yields its terminal event after the cancel"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let cancel = ctx.cancel().clone();
        let out = async_stream::stream! {
            yield AgentEvent::RunStarted { agent: "late".into() };
            cancel.cancelled().await;
            yield AgentEvent::MessageOutput {
                item: Item::AssistantMessage {
                    content: vec![ContentPart::Text { text: "late".into() }],
                    agent: Some("late".into()),
                },
            };
            yield AgentEvent::RunCompleted { usage: TokenUsage::default() };
        };
        Ok(Box::pin(out))
    }
}

/// Fires the run token on the first turn start.
struct CancelOnTurnStart;

#[async_trait]
impl Hook<()> for CancelOnTurnStart {
    async fn on_event(&self, ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::OnTurnStart { .. }) {
            ctx.cancel().cancel();
        }
        HookDecision::Allow
    }
}

/// The text of each `ToolReturned` for `call_id` in `events`, in log order.
fn returned_texts(events: &[SessionEvent], call_id: &str) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ToolReturned {
                call_id: id,
                content,
                ..
            } if id == call_id => Some(
                content
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect()
}

fn timeout_config() -> RunConfig {
    RunConfig::new().with_timeout(DEADLINE)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_keeps_the_real_result_of_a_token_aware_tool() {
    let model = MockModel::with_scripts(vec![vec![
        ModelEvent::ToolCallDelta {
            call_id: "c0".into(),
            name: Some("wait".into()),
            args_delta: "{}".into(),
        },
        ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]]);
    let agent = text_agent(model, vec![TokenAwareTool::new() as Arc<dyn Tool<()>>]);
    let session = Arc::new(MemorySession::new());
    let caller = CancellationToken::new();
    let ctx = run_context_with_session_and_cancel(session.clone(), caller.clone());
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            timeout_config(),
        ),
    )
    .await
    .expect("the run must end");
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    let events = session.events(None).await.unwrap();
    let texts = returned_texts(&events, "c0");
    assert_eq!(texts.len(), 1, "one stored result for c0: {texts:?}");
    assert!(texts[0].contains("stopped"), "got {texts:?}");
    assert!(!texts[0].contains(CANCELLED), "got {texts:?}");
    assert!(
        !caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_does_not_fire_the_caller_token() {
    let agent = text_agent(Arc::new(PendingModel), Vec::new());
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            timeout_config(),
        ),
    )
    .await
    .expect("the run must end");
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    assert!(
        !caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_run_cancel_reaches_the_caller_token() {
    let agent = text_agent(Arc::new(PendingModel), Vec::new());
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(
        caller.clone(),
        vec![Arc::new(CancelOnTurnStart) as Arc<dyn Hook<()>>],
    );
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("the run must end");
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert!(
        caller.is_cancelled(),
        "an in-run cancel must fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_in_the_drain_after_the_deadline_wins() {
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            &LateTerminalAgent,
            ctx,
            AgentInput::from_user_text("go"),
            timeout_config(),
        ),
    )
    .await
    .expect("the run must end");
    let r = res.expect("the terminal event in the drain must win");
    assert_eq!(r.final_output, "late");
    assert_eq!(r.stop_reason, StopReason::Completed);
    assert!(
        !caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_in_the_drain_after_the_deadline_wins_streamed() {
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let events: Vec<AgentEvent> = tokio::time::timeout(LIMIT, async {
        let rs = TokioRunner
            .run_streamed(
                &LateTerminalAgent,
                ctx,
                AgentInput::from_user_text("go"),
                timeout_config(),
            )
            .await
            .expect("the stream must start");
        rs.events.collect().await
    })
    .await
    .expect("the run must end");
    let terminals = events.iter().filter(|e| e.is_terminal()).count();
    assert_eq!(terminals, 1, "exactly one terminal event: {events:?}");
    assert!(
        matches!(events.last(), Some(AgentEvent::RunCompleted { .. })),
        "got {events:?}"
    );
}

/// An agent that fires its own token, then waits forever. Its stream stays
/// `Pending`, so the cancel arm of the runner sees the cancel, not the end of
/// the stream.
struct CancelThenHangAgent;

#[async_trait]
impl Agent<()> for CancelThenHangAgent {
    fn name(&self) -> &str {
        "hang"
    }
    fn description(&self) -> &str {
        "fires its token, then waits forever"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let cancel = ctx.cancel().clone();
        let out = async_stream::stream! {
            yield AgentEvent::RunStarted { agent: "hang".into() };
            cancel.cancel();
            std::future::pending::<()>().await;
        };
        Ok(Box::pin(out))
    }
}

/// An agent that fires its own token, then yields `RunStarted` and
/// `RunCompleted` at once. Both events are ready when the stream is polled.
struct CancelThenCompleteAgent;

#[async_trait]
impl Agent<()> for CancelThenCompleteAgent {
    fn name(&self) -> &str {
        "cancel-complete"
    }
    fn description(&self) -> &str {
        "fires its token, then completes at once"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let cancel = ctx.cancel().clone();
        let out = async_stream::stream! {
            cancel.cancel();
            yield AgentEvent::RunStarted { agent: "cancel-complete".into() };
            yield AgentEvent::RunCompleted { usage: TokenUsage::default() };
        };
        Ok(Box::pin(out))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_run_cancel_with_ready_terminal_reaches_the_caller_token_streamed() {
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    tokio::time::timeout(LIMIT, async {
        let mut rs = TokioRunner
            .run_streamed(
                &CancelThenCompleteAgent,
                ctx,
                AgentInput::from_user_text("go"),
                RunConfig::default(),
            )
            .await
            .expect("the stream must start");
        // Stop at the terminal event. Do not poll the stream again.
        while let Some(ev) = rs.events.next().await {
            if ev.is_terminal() {
                break;
            }
        }
        drop(rs);
    })
    .await
    .expect("the run must end");
    assert!(
        caller.is_cancelled(),
        "an in-run cancel must fire the caller token even when a terminal event is ready"
    );
}

/// A future that wakes itself and returns `Pending` once, then is ready.
struct SelfWakeOnce(bool);

impl std::future::Future for SelfWakeOnce {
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

/// Like `LateTerminalAgent`, but after the cancel its stream returns one
/// self-woken `Pending` before the message. So the runner's poll after the
/// cancel sees no item, and the cancel arm runs. The message and
/// `RunCompleted` can then come only from the drain.
struct SelfWakeLateTerminalAgent;

#[async_trait]
impl Agent<()> for SelfWakeLateTerminalAgent {
    fn name(&self) -> &str {
        "late"
    }
    fn description(&self) -> &str {
        "yields its terminal event after the cancel and one self-wake"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let cancel = ctx.cancel().clone();
        let out = async_stream::stream! {
            yield AgentEvent::RunStarted { agent: "late".into() };
            cancel.cancelled().await;
            SelfWakeOnce(false).await;
            yield AgentEvent::MessageOutput {
                item: Item::AssistantMessage {
                    content: vec![ContentPart::Text { text: "late".into() }],
                    agent: Some("late".into()),
                },
            };
            yield AgentEvent::RunCompleted { usage: TokenUsage::default() };
        };
        Ok(Box::pin(out))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_in_the_drain_after_a_caller_cancel_wins() {
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let firer = caller.clone();
    tokio::spawn(async move {
        tokio::time::sleep(DEADLINE).await;
        firer.cancel();
    });
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            &SelfWakeLateTerminalAgent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("the run must end");
    let r = res.expect("the terminal event in the drain must win");
    assert_eq!(r.final_output, "late");
    assert_eq!(r.stop_reason, StopReason::Completed);
    assert!(caller.is_cancelled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_run_cancel_of_a_pending_agent_reaches_the_caller_token() {
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            &CancelThenHangAgent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("the run must end");
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert!(
        caller.is_cancelled(),
        "an in-run cancel must fire the caller token"
    );
}

/// An agent that fires its token inside `run`, before it gives a stream.
/// With `fail`, `run` then returns an error. Else it gives a stream with
/// `RunStarted` and `RunCompleted`.
struct CancelInRunAgent {
    fail: bool,
}

#[async_trait]
impl Agent<()> for CancelInRunAgent {
    fn name(&self) -> &str {
        "cancel-in-run"
    }
    fn description(&self) -> &str {
        "fires its token before it gives a stream"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        ctx.cancel().cancel();
        if self.fail {
            return Err(AgentError::Other(anyhow::anyhow!("setup failed")));
        }
        let out = async_stream::stream! {
            yield AgentEvent::RunStarted { agent: "cancel-in-run".into() };
            yield AgentEvent::RunCompleted { usage: TokenUsage::default() };
        };
        Ok(Box::pin(out))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_agent_run_that_fails_reaches_the_caller_token() {
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            &CancelInRunAgent { fail: true },
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("the run must end");
    assert!(matches!(res, Err(RunError::Agent(_))), "got {res:?}");
    assert!(
        caller.is_cancelled(),
        "a cancel inside agent.run must fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_agent_run_that_fails_reaches_the_caller_token_streamed() {
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run_streamed(
            &CancelInRunAgent { fail: true },
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("the run must end");
    assert!(
        matches!(res, Err(RunError::Agent(_))),
        "got {:?}",
        res.err()
    );
    assert!(
        caller.is_cancelled(),
        "a cancel inside agent.run must fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_agent_run_reaches_the_caller_token_before_the_stream_is_polled() {
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run_streamed(
            &CancelInRunAgent { fail: false },
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("the run must end");
    let streamed = res.expect("the run gives a stream");
    assert!(
        caller.is_cancelled(),
        "a cancel inside agent.run must fire the caller token at once"
    );
    drop(streamed);
}

/// The drain bound of the runner (`MAX_DRAIN_EVENTS` in the runner).
const DRAIN_CAP: usize = 4096;

/// More ready events than the drain bound. Finite, so the old code ends.
const FLOOD: usize = 200_000;

/// An agent that waits for its token, then yields `FLOOD` ready events with
/// no wait. `pulled` counts the events that the runner took.
struct FloodAfterCancelAgent {
    pulled: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl Agent<()> for FloodAfterCancelAgent {
    fn name(&self) -> &str {
        "flood"
    }
    fn description(&self) -> &str {
        "yields many ready events after the cancel"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let cancel = ctx.cancel().clone();
        let pulled = Arc::clone(&self.pulled);
        let out = async_stream::stream! {
            yield AgentEvent::RunStarted { agent: "flood".into() };
            cancel.cancelled().await;
            for _ in 0..FLOOD {
                pulled.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                yield AgentEvent::ModelUsage { usage: TokenUsage::default() };
            }
        };
        Ok(Box::pin(out))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_after_the_deadline_stops_at_its_bound() {
    let pulled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let agent = FloodAfterCancelAgent {
        pulled: Arc::clone(&pulled),
    };
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let res = tokio::time::timeout(
        LIMIT,
        TokioRunner.run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            timeout_config(),
        ),
    )
    .await
    .expect("the run must end");
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    let n = pulled.load(std::sync::atomic::Ordering::SeqCst);
    assert!(n <= DRAIN_CAP, "the drain took {n} events");
    assert!(!caller.is_cancelled());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_after_the_deadline_stops_at_its_bound_streamed() {
    let pulled = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let agent = FloodAfterCancelAgent {
        pulled: Arc::clone(&pulled),
    };
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let events: Vec<AgentEvent> = tokio::time::timeout(LIMIT, async {
        let rs = TokioRunner
            .run_streamed(
                &agent,
                ctx,
                AgentInput::from_user_text("go"),
                timeout_config(),
            )
            .await
            .expect("the stream must start");
        rs.events.collect().await
    })
    .await
    .expect("the run must end");
    let usage = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ModelUsage { .. }))
        .count();
    assert!(usage <= DRAIN_CAP, "the drain yielded {usage} events");
    let terminals = events.iter().filter(|e| e.is_terminal()).count();
    assert_eq!(terminals, 1, "exactly one terminal event");
    assert!(
        matches!(events.last(), Some(AgentEvent::RunFailed { .. })),
        "the run must end with the timeout terminal: {:?}",
        events.last()
    );
    let n = pulled.load(std::sync::atomic::Ordering::SeqCst);
    assert!(n <= DRAIN_CAP, "the drain took {n} events");
}

/// An agent whose `run` fires its token, then waits for `release` before it
/// gives a stream. The test fires `release` only after it sees the caller
/// token fire.
struct CancelThenWaitInRunAgent {
    release: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Agent<()> for CancelThenWaitInRunAgent {
    fn name(&self) -> &str {
        "cancel-wait"
    }
    fn description(&self) -> &str {
        "fires its token in run, then waits"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        ctx.cancel().cancel();
        self.release.notified().await;
        let out = async_stream::stream! {
            yield AgentEvent::RunStarted { agent: "cancel-wait".into() };
            yield AgentEvent::RunCompleted { usage: TokenUsage::default() };
        };
        Ok(Box::pin(out))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_pending_agent_run_reaches_the_caller_token_at_once() {
    let release = Arc::new(tokio::sync::Notify::new());
    let agent = CancelThenWaitInRunAgent {
        release: Arc::clone(&release),
    };
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let task = tokio::spawn(async move {
        TokioRunner
            .run(
                &agent,
                ctx,
                AgentInput::from_user_text("go"),
                RunConfig::default(),
            )
            .await
    });
    tokio::time::timeout(LIMIT, caller.cancelled())
        .await
        .expect("the cancel must reach the caller token while agent.run waits");
    release.notify_one();
    let res = tokio::time::timeout(LIMIT, task)
        .await
        .expect("the run must end")
        .expect("the run task must not panic");
    let r = res.expect("the run must finish after the cancel in agent.run");
    assert_eq!(r.stop_reason, StopReason::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_pending_agent_run_reaches_the_caller_token_at_once_streamed() {
    let release = Arc::new(tokio::sync::Notify::new());
    let agent = CancelThenWaitInRunAgent {
        release: Arc::clone(&release),
    };
    let caller = CancellationToken::new();
    let ctx = run_context_with_cancel_and_hooks(caller.clone(), Vec::new());
    let task = tokio::spawn(async move {
        let rs = TokioRunner
            .run_streamed(
                &agent,
                ctx,
                AgentInput::from_user_text("go"),
                RunConfig::default(),
            )
            .await
            .expect("the stream must start");
        rs.events.collect::<Vec<AgentEvent>>().await
    });
    tokio::time::timeout(LIMIT, caller.cancelled())
        .await
        .expect("the cancel must reach the caller token while agent.run waits");
    release.notify_one();
    let events = tokio::time::timeout(LIMIT, task)
        .await
        .expect("the run must end")
        .expect("the run task must not panic");
    assert!(
        matches!(events.last(), Some(AgentEvent::RunCompleted { .. })),
        "the stream must end with RunCompleted: {:?}",
        events.last()
    );
}

/// An agent that waits for its token, then yields ready branch markers with no
/// wait. With `usage`, it gives `DRAIN_CAP` pairs of a marker and a
/// `ModelUsage`, and each marker has a different path. Without `usage`, it
/// gives `FLOOD` markers and no other event.
struct MarkerAfterCancelAgent {
    usage: bool,
}

#[async_trait]
impl Agent<()> for MarkerAfterCancelAgent {
    fn name(&self) -> &str {
        "markers"
    }
    fn description(&self) -> &str {
        "yields ready branch markers after the cancel"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let cancel = ctx.cancel().clone();
        let usage = self.usage;
        let out = async_stream::stream! {
            yield AgentEvent::RunStarted { agent: "markers".into() };
            cancel.cancelled().await;
            for i in 0..if usage { DRAIN_CAP } else { FLOOD } {
                yield AgentEvent::BranchChanged { path: vec![i.to_string()] };
                if usage {
                    yield AgentEvent::ModelUsage { usage: TokenUsage::default() };
                }
            }
        };
        Ok(Box::pin(out))
    }
}

/// Run a `MarkerAfterCancelAgent` to its timeout and collect the events.
async fn events_of_marker_run(usage: bool) -> Vec<AgentEvent> {
    let ctx = run_context_with_cancel_and_hooks(CancellationToken::new(), Vec::new());
    tokio::time::timeout(LIMIT, async {
        let rs = TokioRunner
            .run_streamed(
                &MarkerAfterCancelAgent { usage },
                ctx,
                AgentInput::from_user_text("go"),
                timeout_config(),
            )
            .await
            .expect("the stream must start");
        rs.events.collect().await
    })
    .await
    .expect("the run must end")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn markers_do_not_count_in_the_drain() {
    let events = events_of_marker_run(true).await;
    let usage = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::ModelUsage { .. }))
        .count();
    assert_eq!(usage, DRAIN_CAP, "the drain must keep each ModelUsage");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_marker_stream_stops_at_the_bound() {
    let events = events_of_marker_run(false).await;
    let markers = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::BranchChanged { .. }))
        .count();
    assert!(markers > 0, "the drain must yield the ready markers");
    // The first marker does not count, because no marker is before it.
    assert!(
        markers <= DRAIN_CAP + 1,
        "the drain yielded {markers} markers"
    );
}
