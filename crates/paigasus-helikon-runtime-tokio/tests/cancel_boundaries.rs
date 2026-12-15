//! A cancelled model turn ends as `Cancelled`, never as a completed run (SMA-869).

#[path = "common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use paigasus_helikon_core::{
    open_deferrals, project, Agent, AgentEvent, AgentInput, ApprovalHandler, ApprovalOutcome,
    CancellationToken, CheckpointDecision, ContentPart, FinishReason, Hook, HookDecision,
    HookEvent, Item, LlmAgent, MemorySession, ModelError, ModelEvent, PermissionDecision,
    PermissionPolicy, RunConfig, RunContext, RunError, Runner, Session, SessionEvent, StopReason,
    Tool, ToolContext, ToolError, ToolOutput, TurnBoundary, TurnCheckpoint,
};
use paigasus_helikon_deferral_testkit::{assert_tool_calls_paired, RequestLog};
use paigasus_helikon_runtime_tokio::TokioRunner;

use common::{
    run_context_with_cancel, run_context_with_cancel_and_hooks,
    run_context_with_session_and_cancel, text_agent, CancelScriptModel, Step,
};

fn delta(text: &str) -> Step {
    Step::Emit(ModelEvent::TokenDelta { text: text.into() })
}

fn finish() -> Step {
    Step::Emit(ModelEvent::Finish {
        reason: FinishReason::Stop,
    })
}

fn cancel_mid_text() -> Vec<Step> {
    vec![delta("par"), Step::Cancel, delta("tial"), finish()]
}

fn assistant_texts(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::AssistantMessage { content, .. } => Some(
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_text_stream_is_cancelled() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![cancel_mid_text()]);
    let agent = text_agent(model, Vec::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_text_stream_is_cancelled_streamed() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![cancel_mid_text()]);
    let agent = text_agent(model, Vec::new());
    let rs = TokioRunner
        .run_streamed(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await
        .expect("stream starts");
    // The streamed path has no `RunError`. A cancel ends the stream with the
    // synthetic `RunFailed { "run cancelled" }` terminal, never `RunCompleted`.
    let events: Vec<AgentEvent> = rs.events.collect().await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RunCompleted { .. })),
        "a cancelled run must not complete: {events:?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::RunFailed { error }) if error == "run cancelled"
        ),
        "last event must be the cancel terminal: {events:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_text_turn_is_not_stored() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![cancel_mid_text()]);
    let agent = text_agent(model, Vec::new());
    let session = Arc::new(MemorySession::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_session_and_cancel(session.clone() as Arc<dyn Session>, token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    let events = session.events(None).await.unwrap();
    let snap = project(&events);
    let texts = assistant_texts(&snap.messages);
    assert!(
        !texts.iter().any(|t| t.contains("par")),
        "cut turn must not be stored: {texts:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_invoke_error_after_cancel_is_cancelled() {
    let token = CancellationToken::new();
    let model =
        CancelScriptModel::invoke_error_after_cancel(token.clone(), ModelError::Unavailable);
    let agent = text_agent(model, Vec::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn model_stream_error_after_cancel_is_cancelled() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(
        token.clone(),
        vec![vec![
            delta("a"),
            Step::Cancel,
            Step::Fail(ModelError::Other(anyhow::anyhow!("reset"))),
        ]],
    );
    let agent = text_agent(model, Vec::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
}

/// A cancel after `Finish` must not undo a turn that already ended (goal 12).
///
/// This test is deterministic only while nothing returns `Pending` between the
/// end of the stream and `RunCompleted`. A later async step there lets the
/// cancel win. The failure then looks like a regression of check 6.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_after_finish_still_completes() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(
        token.clone(),
        vec![vec![delta("done"), finish(), Step::Cancel]],
    );
    let agent = text_agent(model, Vec::new());
    let session = Arc::new(MemorySession::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_session_and_cancel(session.clone() as Arc<dyn Session>, token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    let r = res.expect("a turn that finished must complete");
    assert_eq!(r.stop_reason, StopReason::Completed);
    assert_eq!(r.final_output, "done");
    let events = session.events(None).await.unwrap();
    let snap = project(&events);
    assert!(
        assistant_texts(&snap.messages).iter().any(|t| t == "done"),
        "finished turn must be stored: {:?}",
        snap.messages
    );
}

/// Regression guard: a stream with no `Finish` and no cancel still completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn text_turn_without_finish_and_without_cancel_completes() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![vec![delta("ok")]]);
    let agent = text_agent(model, Vec::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    let r = res.expect("must complete");
    assert_eq!(r.final_output, "ok");
}

/// Counts calls. Fires `cancel` when set, then returns `Ok` at once.
struct CountingTool {
    name: String,
    schema: serde_json::Value,
    calls: AtomicUsize,
    cancel: Option<CancellationToken>,
}

impl CountingTool {
    fn new(cancel: Option<CancellationToken>) -> Arc<Self> {
        Self::named("count", cancel)
    }

    /// A counting tool with this name. `new(cancel)` stays `named("count", cancel)`.
    fn named(name: &str, cancel: Option<CancellationToken>) -> Arc<Self> {
        Arc::new(Self {
            name: name.to_owned(),
            schema: serde_json::json!({"type": "object"}),
            calls: AtomicUsize::new(0),
            cancel,
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Tool<()> for CountingTool {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "counts calls"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(c) = &self.cancel {
            c.cancel();
        }
        Ok(ToolOutput::new(serde_json::json!({"ok": true})))
    }
}

/// Fires the run token after a tool returned.
struct CancelAfterToolHook;

#[async_trait]
impl Hook<()> for CancelAfterToolHook {
    async fn on_event(&self, ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::PostToolUse { .. }) {
            ctx.cancel().cancel();
        }
        HookDecision::Allow
    }
}

/// Fires the run token when the first turn starts.
struct CancelOnTurnStartHook;

#[async_trait]
impl Hook<()> for CancelOnTurnStartHook {
    async fn on_event(&self, ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::OnTurnStart { .. }) {
            ctx.cancel().cancel();
        }
        HookDecision::Allow
    }
}

/// Counts `at_boundary` calls.
struct CountingCheckpoint {
    calls: AtomicUsize,
}

#[async_trait]
impl TurnCheckpoint<()> for CountingCheckpoint {
    async fn at_boundary(&self, _: &RunContext<()>, _: &TurnBoundary) -> CheckpointDecision {
        self.calls.fetch_add(1, Ordering::SeqCst);
        CheckpointDecision::Continue
    }
}

fn tool_call_turn(name: &str) -> Vec<Step> {
    vec![
        Step::Emit(ModelEvent::ToolCallDelta {
            call_id: "c0".into(),
            name: Some(name.into()),
            args_delta: "{}".into(),
        }),
        Step::Emit(ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        }),
    ]
}

fn late_text_turn() -> Vec<Step> {
    vec![delta("late"), finish()]
}

const CANCELLED: &str = "tool call did not complete (run cancelled/timed out)";

/// One model turn with two tool calls: `c0` to `a`, `c1` to `b`, then `Finish(ToolCalls)`.
fn two_call_turn(a: &str, b: &str) -> Vec<Step> {
    let call = |id: &str, name: &str| {
        Step::Emit(ModelEvent::ToolCallDelta {
            call_id: id.into(),
            name: Some(name.into()),
            args_delta: "{}".into(),
        })
    };
    vec![
        call("c0", a),
        call("c1", b),
        Step::Emit(ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        }),
    ]
}

/// `RunConfig` with `parallel_tool_call_limit = 1`.
fn limit_one() -> RunConfig {
    let mut cfg = RunConfig::default();
    cfg.parallel_tool_call_limit = std::num::NonZeroUsize::new(1);
    cfg
}

/// `limit_one()` with `max_turns = 1`.
fn last_turn() -> RunConfig {
    let mut cfg = limit_one();
    cfg.max_turns = 1;
    cfg
}

/// Defers every call to `pay`; allows the rest.
struct DeferPay;

#[async_trait]
impl PermissionPolicy<()> for DeferPay {
    async fn check(
        &self,
        _ctx: &RunContext<()>,
        tool: &str,
        _args: &serde_json::Value,
    ) -> PermissionDecision {
        if tool == "pay" {
            PermissionDecision::Defer {
                prompt: "pay?".to_owned(),
            }
        } else {
            PermissionDecision::Allow
        }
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

/// The batch exit stops this run before the second model call: the token fired
/// during the batch, so the batch ends the run and `TurnStarted` is not reached.
/// The test fails on `main`: there the second turn starts and `model.calls()` is 2.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_between_turns_makes_no_second_model_call() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(
        token.clone(),
        vec![tool_call_turn("count"), late_text_turn()],
    );
    let tool = CountingTool::new(None);
    let agent = text_agent(model.clone(), vec![tool as Arc<dyn Tool<()>>]);
    let ctx = run_context_with_cancel_and_hooks(token, vec![Arc::new(CancelAfterToolHook)]);
    let res = TokioRunner
        .run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(model.calls(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_between_turns_skips_the_turn_checkpoint() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(
        token.clone(),
        vec![tool_call_turn("count"), late_text_turn()],
    );
    let tool = CountingTool::new(None);
    let agent = text_agent(model.clone(), vec![tool as Arc<dyn Tool<()>>]);
    let cp = Arc::new(CountingCheckpoint {
        calls: AtomicUsize::new(0),
    });
    let ctx = run_context_with_cancel_and_hooks(token, vec![Arc::new(CancelAfterToolHook)])
        .with_turn_checkpoint(cp.clone() as Arc<dyn TurnCheckpoint<()>>);
    let res = TokioRunner
        .run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(
        cp.calls.load(Ordering::SeqCst),
        0,
        "checkpoint must not run"
    );
}

/// A cancel in the `OnTurnStart` hook fires after check 2 passed. Check 3 (at
/// the model call) alone stops this run, so the model gets no call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_turn_start_hook_makes_no_model_call() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![late_text_turn()]);
    let agent = text_agent(model.clone(), Vec::new());
    let ctx = run_context_with_cancel_and_hooks(token, vec![Arc::new(CancelOnTurnStartHook)]);
    let res = TokioRunner
        .run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(model.calls(), 0);
}

/// The batch exit, not check 2 at `TurnStarted`, stops this run before the
/// second model call. This is not a guard: the test fails on `main`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_while_a_tool_runs_is_cancelled() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(
        token.clone(),
        vec![tool_call_turn("count"), late_text_turn()],
    );
    let tool = CountingTool::new(Some(token.clone()));
    let agent = text_agent(model.clone(), vec![tool as Arc<dyn Tool<()>>]);
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(model.calls(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_after_tool_call_finish_runs_no_tool() {
    let token = CancellationToken::new();
    let mut turn = tool_call_turn("count");
    turn.push(Step::Cancel);
    let model = CancelScriptModel::new(token.clone(), vec![turn]);
    let tool = CountingTool::new(None);
    let agent = text_agent(model, vec![tool.clone() as Arc<dyn Tool<()>>]);
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(tool.calls(), 0, "no tool may run after a cancel");
}

/// Through `run_streamed` a cancel is the synthetic `RunFailed { "run cancelled" }`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_after_transfer_finish_does_no_handoff() {
    let token = CancellationToken::new();
    let mut turn = tool_call_turn("transfer_to_target");
    turn.push(Step::Cancel);
    let model = CancelScriptModel::new(token.clone(), vec![turn]);
    let target_model = CancelScriptModel::new(token.clone(), vec![late_text_turn()]);
    let target = LlmAgent::builder::<()>()
        .name("target")
        .shared_model(target_model)
        .build();
    let agent = LlmAgent::builder::<()>()
        .name("root")
        .shared_model(model)
        .handoff(target)
        .build();
    let rs = TokioRunner
        .run_streamed(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await
        .expect("stream starts");
    let events: Vec<AgentEvent> = rs.events.collect().await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::HandoffItem { .. })),
        "no handoff after a cancel: {events:?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::RunFailed { error }) if error == "run cancelled"
        ),
        "last event must be the cancel terminal: {events:?}"
    );
}

/// A consumer can cancel while `HandoffItem` is delivered. The live handoff
/// path checks the token again, so the target does not start and no
/// "transferred to" result appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_on_handoff_item_starts_no_target() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("transfer_to_target")]);
    let target_model = CancelScriptModel::new(token.clone(), vec![late_text_turn()]);
    let target = LlmAgent::builder::<()>()
        .name("target")
        .shared_model(target_model)
        .build();
    let agent = LlmAgent::builder::<()>()
        .name("root")
        .shared_model(model)
        .handoff(target)
        .build();
    let rs = TokioRunner
        .run_streamed(
            &agent,
            run_context_with_cancel(token.clone()),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await
        .expect("stream starts");
    let mut events = Vec::new();
    let mut stream = rs.events;
    while let Some(ev) = stream.next().await {
        if matches!(ev, AgentEvent::HandoffItem { .. }) {
            token.cancel();
        }
        events.push(ev);
    }
    let handoff_at = events
        .iter()
        .position(|e| matches!(e, AgentEvent::HandoffItem { .. }))
        .expect("the handoff item is emitted");
    assert!(
        !events[handoff_at..]
            .iter()
            .any(|e| matches!(e, AgentEvent::AgentUpdated { .. })),
        "the target must not start: {events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolOutputItem { item: Item::ToolResult { content, .. } }
                if content.iter().any(|p| matches!(
                    p, ContentPart::Text { text } if text.contains("transferred to")
                ))
        )),
        "no transfer result for a target that did not run: {events:?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::RunFailed { error }) if error == "run cancelled"
        ),
        "last event must be the cancel terminal: {events:?}"
    );
}

/// Counts `OnRunStart` events.
struct CountRunStarts {
    seen: AtomicUsize,
}

#[async_trait]
impl Hook<()> for CountRunStarts {
    async fn on_event(&self, _ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::OnRunStart) {
            self.seen.fetch_add(1, Ordering::SeqCst);
        }
        HookDecision::Allow
    }
}

/// A consumer can cancel while `AgentUpdated` is delivered. The live handoff
/// path checks the token again, so the target does not poll its stream: no
/// `OnRunStart` for the target and no model call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_on_agent_updated_starts_no_target_run() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("transfer_to_target")]);
    let target_model = CancelScriptModel::new(token.clone(), vec![late_text_turn()]);
    let target = LlmAgent::builder::<()>()
        .name("target")
        .shared_model(target_model.clone())
        .build();
    let agent = LlmAgent::builder::<()>()
        .name("root")
        .shared_model(model)
        .handoff(target)
        .build();
    let hook = Arc::new(CountRunStarts {
        seen: AtomicUsize::new(0),
    });
    let ctx =
        run_context_with_cancel_and_hooks(token.clone(), vec![hook.clone() as Arc<dyn Hook<()>>]);
    let rs = TokioRunner
        .run_streamed(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await
        .expect("stream starts");
    let mut events = Vec::new();
    let mut stream = rs.events;
    while let Some(ev) = stream.next().await {
        if matches!(ev, AgentEvent::AgentUpdated { .. }) {
            token.cancel();
        }
        events.push(ev);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::AgentUpdated { .. })),
        "the agent update is emitted: {events:?}"
    );
    assert_eq!(hook.seen.load(Ordering::SeqCst), 1, "only the root starts");
    assert_eq!(target_model.calls(), 0, "the target makes no model call");
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::RunFailed { error }) if error == "run cancelled"
        ),
        "last event must be the cancel terminal: {events:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_last_turn_tools_is_cancelled() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("count")]);
    let tool = CountingTool::new(Some(token.clone()));
    let agent = text_agent(model, vec![tool as Arc<dyn Tool<()>>]);
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            last_turn(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_last_turn_tools_is_cancelled_streamed() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("count")]);
    let tool = CountingTool::new(Some(token.clone()));
    let agent = text_agent(model, vec![tool as Arc<dyn Tool<()>>]);
    let rs = TokioRunner
        .run_streamed(
            &agent,
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
            last_turn(),
        )
        .await
        .expect("stream starts");
    let events: Vec<AgentEvent> = rs.events.collect().await;
    assert!(
        !events.iter().any(|e| matches!(
            e,
            AgentEvent::RunFailed { error } if error.contains("max turns")
        )),
        "a cancelled run must not fail as max turns: {events:?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::RunFailed { error }) if error == "run cancelled"
        ),
        "last event must be the cancel terminal: {events:?}"
    );
}

/// Without a runner, a cut last-turn batch ends with no terminal event.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cut_last_turn_batch_has_no_terminal_without_a_runner() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("count")]);
    let tool = CountingTool::new(Some(token.clone()));
    let mut agent = text_agent(model, vec![tool as Arc<dyn Tool<()>>]);
    agent.config.max_turns = 1;
    let events: Vec<AgentEvent> = agent
        .run(
            run_context_with_cancel(token),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap()
        .collect()
        .await;
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "no terminal event expected: {events:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_deferred_batch_is_cancelled() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![two_call_turn("pay", "count")]);
    let pay = CountingTool::named("pay", None);
    let count = CountingTool::new(Some(token.clone()));
    let agent = text_agent(
        model,
        vec![pay as Arc<dyn Tool<()>>, count as Arc<dyn Tool<()>>],
    );
    let session = Arc::new(MemorySession::new());
    let ctx = run_context_with_session_and_cancel(session.clone() as Arc<dyn Session>, token)
        .with_permission_policy(Arc::new(DeferPay))
        .with_deferred_tool_calls(true);
    let rs = TokioRunner
        .run_streamed(&agent, ctx, AgentInput::from_user_text("go"), limit_one())
        .await
        .expect("stream starts");
    let events: Vec<AgentEvent> = rs.events.collect().await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::ApprovalRequested { .. })),
        "no approval request after a cancel: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RunDeferred { .. })),
        "no deferral after a cancel: {events:?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::RunFailed { error }) if error == "run cancelled"
        ),
        "last event must be the cancel terminal: {events:?}"
    );
    let log = session.events(None).await.unwrap();
    assert!(open_deferrals(&log).is_empty(), "no open deferral: {log:?}");
    assert_eq!(returned_texts(&log, "c0"), vec![CANCELLED.to_owned()]);
    let c1 = returned_texts(&log, "c1");
    assert_eq!(c1.len(), 1, "{c1:?}");
    assert_ne!(c1[0], CANCELLED);
    assert!(c1[0].contains("ok"), "{c1:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finished_call_keeps_its_result_after_cancel_on_last_turn() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("count")]);
    let tool = CountingTool::new(Some(token.clone()));
    let agent = text_agent(model, vec![tool as Arc<dyn Tool<()>>]);
    let session = Arc::new(MemorySession::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_session_and_cancel(session.clone() as Arc<dyn Session>, token),
            AgentInput::from_user_text("go"),
            last_turn(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    let log = session.events(None).await.unwrap();
    let texts = returned_texts(&log, "c0");
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert_ne!(texts[0], CANCELLED);
    assert!(texts[0].contains("ok"), "{texts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finished_call_keeps_its_result_after_cancel_on_earlier_turn() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(
        token.clone(),
        vec![tool_call_turn("count"), late_text_turn()],
    );
    let tool = CountingTool::new(Some(token.clone()));
    let agent = text_agent(model.clone(), vec![tool as Arc<dyn Tool<()>>]);
    let session = Arc::new(MemorySession::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_session_and_cancel(session.clone() as Arc<dyn Session>, token),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(model.calls(), 1);
    let log = session.events(None).await.unwrap();
    let texts = returned_texts(&log, "c0");
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert_ne!(texts[0], CANCELLED);
    assert!(texts[0].contains("ok"), "{texts:?}");
}

/// A consumer cancels while `ToolOutputItem` is delivered. The `TurnStarted`
/// check stops the run before the turn checkpoint and the second model call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consumer_cancel_on_tool_output_skips_the_checkpoint() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(
        token.clone(),
        vec![tool_call_turn("count"), late_text_turn()],
    );
    let tool = CountingTool::new(None);
    let agent = text_agent(model.clone(), vec![tool as Arc<dyn Tool<()>>]);
    let cp = Arc::new(CountingCheckpoint {
        calls: AtomicUsize::new(0),
    });
    let ctx = run_context_with_cancel(token.clone())
        .with_turn_checkpoint(cp.clone() as Arc<dyn TurnCheckpoint<()>>);
    let rs = TokioRunner
        .run_streamed(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await
        .expect("stream starts");
    let mut events = Vec::new();
    let mut stream = rs.events;
    while let Some(ev) = stream.next().await {
        if matches!(ev, AgentEvent::ToolOutputItem { .. }) {
            token.cancel();
        }
        events.push(ev);
    }
    assert_eq!(
        cp.calls.load(Ordering::SeqCst),
        0,
        "checkpoint must not run"
    );
    assert_eq!(model.calls(), 1);
    assert!(
        matches!(
            events.last(),
            Some(AgentEvent::RunFailed { error }) if error == "run cancelled"
        ),
        "last event must be the cancel terminal: {events:?}"
    );
}

/// Counts `PreToolUse` events. On the first one it fires the run token
/// (`ctx.cancel().cancel()`), and returns `Deny { reason }` when `deny` is set.
struct CancelOnFirstPreToolUse {
    seen: AtomicUsize,
    deny: Option<String>,
}

impl CancelOnFirstPreToolUse {
    fn new(deny: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: AtomicUsize::new(0),
            deny,
        })
    }

    fn seen(&self) -> usize {
        self.seen.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Hook<()> for CancelOnFirstPreToolUse {
    async fn on_event(&self, ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::PreToolUse { .. }) {
            if self.seen.fetch_add(1, Ordering::SeqCst) == 0 {
                ctx.cancel().cancel();
            }
            if let Some(reason) = &self.deny {
                return HookDecision::Deny {
                    reason: reason.clone(),
                };
            }
        }
        HookDecision::Allow
    }
}

/// Returns `PermissionDecision::AskUser { prompt: "ok?" }` for every call.
struct AskAll;

#[async_trait]
impl PermissionPolicy<()> for AskAll {
    async fn check(
        &self,
        _ctx: &RunContext<()>,
        _tool: &str,
        _args: &serde_json::Value,
    ) -> PermissionDecision {
        PermissionDecision::AskUser {
            prompt: "ok?".to_owned(),
        }
    }
}

/// Counts `decide` calls, fires `cancel` when set, returns `ApprovalOutcome::Allow`.
struct CountingApproval {
    calls: AtomicUsize,
    cancel: Option<CancellationToken>,
}

impl CountingApproval {
    fn new(cancel: Option<CancellationToken>) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            cancel,
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl ApprovalHandler for CountingApproval {
    async fn decide(
        &self,
        _tool: &str,
        _prompt: &str,
        _args: &serde_json::Value,
    ) -> ApprovalOutcome {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(c) = &self.cancel {
            c.cancel();
        }
        ApprovalOutcome::Allow
    }
}

/// Goal 1: a hook that cancels in `PreToolUse` runs no tool and asks no user.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_pre_tool_use_hook_runs_no_tool() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("count")]);
    let tool = CountingTool::new(None);
    let agent = text_agent(model, vec![tool.clone() as Arc<dyn Tool<()>>]);
    let hook = CancelOnFirstPreToolUse::new(None);
    let approval = CountingApproval::new(None);
    let ctx = run_context_with_cancel_and_hooks(token, vec![hook.clone() as Arc<dyn Hook<()>>])
        .with_permission_policy(Arc::new(AskAll))
        .with_approval_handler(approval.clone() as Arc<dyn ApprovalHandler>);
    let res = TokioRunner
        .run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(tool.calls(), 0);
    assert_eq!(approval.calls(), 0, "no approval after the cancel");
}

/// Goal 1: an approval handler that cancels stops the call before it runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_approval_handler_runs_no_tool() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("count")]);
    let tool = CountingTool::new(None);
    let agent = text_agent(model, vec![tool.clone() as Arc<dyn Tool<()>>]);
    let approval = CountingApproval::new(Some(token.clone()));
    let ctx = run_context_with_cancel(token)
        .with_permission_policy(Arc::new(AskAll))
        .with_approval_handler(approval.clone() as Arc<dyn ApprovalHandler>);
    let res = TokioRunner
        .run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(approval.calls(), 1);
    assert_eq!(tool.calls(), 0);
}

/// Goal 2: a cancel in the hook of the first call skips the next call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_in_first_call_hook_skips_sibling_call() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![two_call_turn("count", "count")]);
    let tool = CountingTool::new(None);
    let agent = text_agent(model, vec![tool.clone() as Arc<dyn Tool<()>>]);
    let hook = CancelOnFirstPreToolUse::new(None);
    let ctx = run_context_with_cancel_and_hooks(token, vec![hook.clone() as Arc<dyn Hook<()>>]);
    let res = TokioRunner
        .run(&agent, ctx, AgentInput::from_user_text("go"), limit_one())
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(hook.seen(), 1, "the second call must not reach its hook");
    assert_eq!(tool.calls(), 0);
}

/// Goal 7: a skipped call is closed as cancelled; a finished call keeps its result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skipped_call_is_closed_as_cancelled() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![two_call_turn("first", "second")]);
    let first = CountingTool::named("first", Some(token.clone()));
    let second = CountingTool::named("second", None);
    let agent = text_agent(
        model,
        vec![
            first.clone() as Arc<dyn Tool<()>>,
            second.clone() as Arc<dyn Tool<()>>,
        ],
    );
    let session = Arc::new(MemorySession::new());
    let res = TokioRunner
        .run(
            &agent,
            run_context_with_session_and_cancel(session.clone() as Arc<dyn Session>, token),
            AgentInput::from_user_text("go"),
            limit_one(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(second.calls(), 0);
    let log = session.events(None).await.unwrap();
    assert_eq!(returned_texts(&log, "c1"), vec![CANCELLED.to_owned()]);
    let first_texts = returned_texts(&log, "c0");
    assert_eq!(first_texts.len(), 1, "{first_texts:?}");
    assert_ne!(first_texts[0], CANCELLED);
}

/// Review Focus 1: a deny result that exists keeps its text after a cancel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deny_after_cancel_keeps_the_deny_result() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![tool_call_turn("count")]);
    let tool = CountingTool::new(None);
    let agent = text_agent(model, vec![tool.clone() as Arc<dyn Tool<()>>]);
    let hook = CancelOnFirstPreToolUse::new(Some("no".into()));
    let session = Arc::new(MemorySession::new());
    let ctx = run_context_with_cancel_and_hooks(token, vec![hook.clone() as Arc<dyn Hook<()>>])
        .with_session(session.clone() as Arc<dyn Session>);
    let res = TokioRunner
        .run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        )
        .await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(tool.calls(), 0);
    let log = session.events(None).await.unwrap();
    assert_eq!(
        returned_texts(&log, "c0"),
        vec!["blocked by PreToolUse hook: no".to_owned()]
    );
}

/// Defers `pay`, denies `blocked`, allows the rest.
struct DeferPayDenyBlocked;

#[async_trait]
impl PermissionPolicy<()> for DeferPayDenyBlocked {
    async fn check(
        &self,
        _ctx: &RunContext<()>,
        tool: &str,
        _args: &serde_json::Value,
    ) -> PermissionDecision {
        match tool {
            "pay" => PermissionDecision::Defer {
                prompt: "pay?".to_owned(),
            },
            "blocked" => PermissionDecision::Deny {
                reason: "no".to_owned(),
            },
            _ => PermissionDecision::Allow,
        }
    }
}

/// A consumer cancels while `PermissionDenied` is delivered. The batch itself
/// completed, so it is not cut: the deferral still ends the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consumer_cancel_on_permission_denied_keeps_the_deferral() {
    let token = CancellationToken::new();
    let model = CancelScriptModel::new(token.clone(), vec![two_call_turn("pay", "blocked")]);
    let pay = CountingTool::named("pay", None);
    let blocked = CountingTool::named("blocked", None);
    let agent = text_agent(
        model,
        vec![pay as Arc<dyn Tool<()>>, blocked as Arc<dyn Tool<()>>],
    );
    let session = Arc::new(MemorySession::new());
    let ctx =
        run_context_with_session_and_cancel(session.clone() as Arc<dyn Session>, token.clone())
            .with_permission_policy(Arc::new(DeferPayDenyBlocked))
            .with_deferred_tool_calls(true);
    let rs = TokioRunner
        .run_streamed(&agent, ctx, AgentInput::from_user_text("go"), limit_one())
        .await
        .expect("stream starts");
    let mut events = Vec::new();
    let mut stream = rs.events;
    while let Some(ev) = stream.next().await {
        if matches!(ev, AgentEvent::PermissionDenied { .. }) {
            token.cancel();
        }
        events.push(ev);
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::PermissionDenied { .. })),
        "the denial is emitted: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::RunDeferred { .. })),
        "a complete batch keeps its deferral: {events:?}"
    );
}

/// A tool that cancels its own `ToolContext` token.
struct SelfCancelTool {
    schema: serde_json::Value,
}

#[async_trait]
impl Tool<()> for SelfCancelTool {
    fn name(&self) -> &str {
        "self_cancel"
    }
    fn description(&self) -> &str {
        "cancels its own token"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        ctx.cancel().cancel();
        Ok(ToolOutput::new(serde_json::json!({"ok": true})))
    }
}

/// Goal 11: the tool token is not the run token. A tool that cancels its own
/// token does not skip the next call and does not end the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_cancelling_its_own_token_does_not_end_the_run() {
    let call = |id: &str, name: &str| ModelEvent::ToolCallDelta {
        call_id: id.into(),
        name: Some(name.into()),
        args_delta: "{}".into(),
    };
    let model = RequestLog::with_scripts(vec![
        vec![
            call("c0", "self_cancel"),
            call("c1", "count"),
            ModelEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![
            ModelEvent::TokenDelta {
                text: "done".into(),
            },
            ModelEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]);
    let count = CountingTool::new(None);
    let agent = text_agent(
        model.clone(),
        vec![
            Arc::new(SelfCancelTool {
                schema: serde_json::json!({"type": "object"}),
            }) as Arc<dyn Tool<()>>,
            count.clone() as Arc<dyn Tool<()>>,
        ],
    );
    let res = TokioRunner
        .run(
            &agent,
            common::noop_run_context(),
            AgentInput::from_user_text("go"),
            limit_one(),
        )
        .await;
    let r = res.expect("the run completes");
    assert_eq!(r.stop_reason, StopReason::Completed);
    assert_eq!(r.final_output, "done");
    assert_eq!(count.calls(), 1);
    assert_eq!(model.requests().len(), 2);
    assert_tool_calls_paired(&model.requests()[1].messages);
}

const TEN_S: std::time::Duration = std::time::Duration::from_secs(10);

/// Records whether its own `ToolContext` token is cancelled when it runs.
struct TokenProbe {
    schema: serde_json::Value,
    seen: std::sync::Mutex<Option<bool>>,
}

#[async_trait]
impl Tool<()> for TokenProbe {
    fn name(&self) -> &str {
        "probe"
    }
    fn description(&self) -> &str {
        "records its token state"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        *self.seen.lock().unwrap() = Some(ctx.cancel().is_cancelled());
        Ok(ToolOutput::new(serde_json::json!({"ok": true})))
    }
}

/// SMA-874: each call has its own token. A sibling does not see the cancel of
/// an earlier call. `limit_one()` runs `c0` to its end before `c1` starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sibling_does_not_see_a_tool_cancel() {
    let call = |id: &str, name: &str| ModelEvent::ToolCallDelta {
        call_id: id.into(),
        name: Some(name.into()),
        args_delta: "{}".into(),
    };
    let model = RequestLog::with_scripts(vec![
        vec![
            call("c0", "self_cancel"),
            call("c1", "probe"),
            ModelEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        vec![
            ModelEvent::TokenDelta {
                text: "done".into(),
            },
            ModelEvent::Finish {
                reason: FinishReason::Stop,
            },
        ],
    ]);
    let probe = Arc::new(TokenProbe {
        schema: serde_json::json!({"type": "object"}),
        seen: std::sync::Mutex::new(None),
    });
    let agent = text_agent(
        model.clone(),
        vec![
            Arc::new(SelfCancelTool {
                schema: serde_json::json!({"type": "object"}),
            }) as Arc<dyn Tool<()>>,
            probe.clone() as Arc<dyn Tool<()>>,
        ],
    );
    let r = tokio::time::timeout(
        TEN_S,
        TokioRunner.run(
            &agent,
            common::noop_run_context(),
            AgentInput::from_user_text("go"),
            limit_one(),
        ),
    )
    .await
    .unwrap()
    .expect("run completes");
    assert_eq!(r.stop_reason, StopReason::Completed);
    assert_eq!(
        *probe.seen.lock().unwrap(),
        Some(false),
        "the sibling saw the tool's cancel"
    );
}

/// Waits for its own token to be cancelled.
struct WaitForCancel {
    schema: serde_json::Value,
    started: Arc<std::sync::atomic::AtomicBool>,
    token: Arc<std::sync::Mutex<Option<CancellationToken>>>,
}

#[async_trait]
impl Tool<()> for WaitForCancel {
    fn name(&self) -> &str {
        "wait"
    }
    fn description(&self) -> &str {
        "waits for its token"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        // Keep a clone of the call token. A run cancel drops this future, so
        // the test reads the token after the run ends.
        *self.token.lock().unwrap() = Some(ctx.cancel().clone());
        self.started.store(true, Ordering::SeqCst);
        ctx.cancel().cancelled().await;
        Ok(ToolOutput::new(serde_json::json!({"ok": true})))
    }
}

/// SMA-874: a run cancel still reaches the token of a running call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_cancel_reaches_a_running_call_token() {
    use std::sync::atomic::AtomicBool;
    let model = RequestLog::with_scripts(vec![vec![
        ModelEvent::ToolCallDelta {
            call_id: "c0".into(),
            name: Some("wait".into()),
            args_delta: "{}".into(),
        },
        ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]]);
    let started = Arc::new(AtomicBool::new(false));
    let call_token: Arc<std::sync::Mutex<Option<CancellationToken>>> =
        Arc::new(std::sync::Mutex::new(None));
    let agent = text_agent(
        model,
        vec![Arc::new(WaitForCancel {
            schema: serde_json::json!({"type": "object"}),
            started: started.clone(),
            token: call_token.clone(),
        }) as Arc<dyn Tool<()>>],
    );
    let token = CancellationToken::new();
    let ctx = common::run_context_with_cancel(token.clone());
    let canceller = {
        let started = started.clone();
        tokio::spawn(async move {
            while !started.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
            token.cancel();
        })
    };
    let r = tokio::time::timeout(
        TEN_S,
        TokioRunner.run(&agent, ctx, AgentInput::from_user_text("go"), limit_one()),
    )
    .await
    .expect("the run did not hang");
    assert!(matches!(r, Err(RunError::Cancelled)), "got {r:?}");
    tokio::time::timeout(TEN_S, canceller)
        .await
        .expect("canceller did not hang")
        .unwrap();
    let call_token = call_token.lock().unwrap().clone().expect("the tool ran");
    assert!(
        call_token.is_cancelled(),
        "the call token did not see the run cancel"
    );
}

/// A session whose reads never return, to model a hung store. It counts
/// `append` calls.
struct HangingSession {
    appends: Arc<AtomicUsize>,
}

#[async_trait]
impl Session for HangingSession {
    async fn append(
        &self,
        _events: &[SessionEvent],
    ) -> Result<(), paigasus_helikon_core::SessionError> {
        self.appends.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn events(
        &self,
        _since: Option<paigasus_helikon_core::SequenceId>,
    ) -> Result<Vec<SessionEvent>, paigasus_helikon_core::SessionError> {
        std::future::pending().await
    }
    async fn snapshot(
        &self,
    ) -> Result<paigasus_helikon_core::ConversationSnapshot, paigasus_helikon_core::SessionError>
    {
        std::future::pending().await
    }
}

/// Build a context over a hanging session and cancel it after 50 ms.
fn hanging_ctx() -> (RunContext<()>, Arc<AtomicUsize>, CancellationToken) {
    let token = CancellationToken::new();
    let appends = Arc::new(AtomicUsize::new(0));
    let session = HangingSession {
        appends: Arc::clone(&appends),
    };
    let canceller = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        canceller.cancel();
    });
    (
        run_context_with_session_and_cancel(Arc::new(session), token.clone()),
        appends,
        token,
    )
}

/// A cancel ends a run that is stuck in the session load, and the input is
/// not appended to the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_session_load_is_cancelled() {
    let (ctx, appends, token) = hanging_ctx();
    let agent = text_agent(CancelScriptModel::new(token, vec![]), Vec::new());
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        TokioRunner.run(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("a cancel must end a run that is stuck in the session load");
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(appends.load(Ordering::SeqCst), 0, "no session append");
}

/// The streaming twin: `run_streamed` returns `Err(Cancelled)` before a
/// stream exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_session_load_is_cancelled_streamed() {
    let (ctx, appends, token) = hanging_ctx();
    let agent = text_agent(CancelScriptModel::new(token, vec![]), Vec::new());
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        TokioRunner.run_streamed(
            &agent,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("a cancel must end a streamed run that is stuck in the session load");
    assert!(
        matches!(res.as_ref().err(), Some(RunError::Cancelled)),
        "expected Err(Cancelled), got {:?}",
        res.as_ref().err()
    );
    assert_eq!(appends.load(Ordering::SeqCst), 0, "no session append");
}
