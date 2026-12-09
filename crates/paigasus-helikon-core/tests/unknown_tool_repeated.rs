//! SMA-908 — repeated calls to unregistered tools fail the run.

#[path = "common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use common::{MockModel, MockTool};
use futures_core::stream::BoxStream;
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, CancellationToken, FinishReason, HookRegistry, Item,
    LlmAgent, MemorySession, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest,
    RunContext, RunError, RunResultStreaming, Session, SessionEvent, SessionRecorder, Tool,
    TracerHandle,
};

/// A [`Model`] that counts the calls to `invoke` and delegates to a
/// [`MockModel`].
struct CountingModel {
    inner: Arc<MockModel>,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Model for CountingModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.invoke(request, cancel).await
    }

    fn capabilities(&self) -> ModelCapabilities {
        self.inner.capabilities()
    }
}

/// One model script: a call to the tool `name`, then `Stop`.
fn call_named(id: &str, name: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::ToolCallDelta {
            call_id: id.into(),
            name: Some(name.into()),
            args_delta: "{}".into(),
        },
        ModelEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]
}

/// One model script: a text answer, then `Stop`.
fn answer(text: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::TokenDelta { text: text.into() },
        ModelEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]
}

/// Four scripts that all call the unknown tool `x`.
fn four_unknown() -> Vec<Vec<ModelEvent>> {
    vec![
        call_named("c1", "x"),
        call_named("c2", "x"),
        call_named("c3", "x"),
        call_named("c4", "x"),
    ]
}

/// An agent with one tool, `search`, and a model that counts its calls.
fn agent_with(scripts: Vec<Vec<ModelEvent>>) -> (impl Agent<()>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let model = Arc::new(CountingModel {
        inner: MockModel::with_scripts(scripts),
        calls: Arc::clone(&calls),
    });
    let search = MockTool::new("search", serde_json::json!("found"));
    let agent = LlmAgent::builder::<()>()
        .name("root")
        .shared_model(model)
        .shared_tool(search as Arc<dyn Tool<()>>)
        .build();
    (agent, calls)
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn repeated_unknown_calls_fail_after_three_turns() {
    let (agent, calls) = agent_with(four_unknown());
    let events: Vec<AgentEvent> = agent
        .run(RunContext::ephemeral(()), AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    assert!(
        matches!(events.last(), Some(AgentEvent::RunFailed { .. })),
        "{events:?}"
    );
    let unknown_outputs = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                AgentEvent::ToolOutputItem { item: Item::ToolResult { content, .. } }
                    if format!("{content:?}").contains("unknown tool: x")
            )
        })
        .count();
    assert_eq!(unknown_outputs, 2, "{events:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 3, "model call count");

    // Collect the typed error through a second, identical run.
    let (agent, _) = agent_with(four_unknown());
    let ctx = RunContext::ephemeral(());
    let failure2 = ctx.failure_handle();
    let stream = agent
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap();
    let err = RunResultStreaming::with_failure(stream, failure2)
        .collect()
        .await
        .expect_err("the run must fail");
    match err {
        RunError::Agent(AgentError::UnknownToolCallsRepeated {
            turns, tool_names, ..
        }) => {
            assert_eq!(turns, 3);
            assert_eq!(tool_names, vec!["x".to_string()]);
        }
        other => panic!("expected UnknownToolCallsRepeated, got {other:?}"),
    }
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn repeated_unknown_calls_are_not_recorded_for_the_third_turn() {
    let (agent, _) = agent_with(four_unknown());
    let session = Arc::new(MemorySession::new());
    let ctx = RunContext::new(
        Arc::new(()),
        Arc::clone(&session) as Arc<dyn Session>,
        HookRegistry::new(),
        TracerHandle::default(),
        CancellationToken::new(),
    );
    let mut recorder = SessionRecorder::new("root");
    let input = AgentInput::from_user_text("go");
    recorder.record_input(&input.messages);
    let events: Vec<AgentEvent> = agent.run(ctx, input).await.unwrap().collect().await;
    for ev in &events {
        recorder.observe(ev);
    }
    session.append(&recorder.drain()).await.unwrap();
    let log = session.events(None).await.unwrap();
    // Guard against a vacuous pass: the log must hold the user message.
    assert!(
        log.iter()
            .any(|e| matches!(e, SessionEvent::UserMessage { .. })),
        "{log:?}"
    );
    let called = log
        .iter()
        .filter(|e| matches!(e, SessionEvent::ToolCalled { .. }))
        .count();
    let returned = log
        .iter()
        .filter(|e| matches!(e, SessionEvent::ToolReturned { .. }))
        .count();
    assert_eq!(called, 2, "{log:?}");
    assert_eq!(returned, 2, "{log:?}");
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn corrected_name_completes() {
    let (agent, calls) = agent_with(vec![
        call_named("c1", "x"),
        call_named("c2", "x"),
        call_named("c3", "search"),
        answer("done"),
    ]);
    let events: Vec<AgentEvent> = agent
        .run(RunContext::ephemeral(()), AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::RunFailed { .. })),
        "{events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::MessageOutput { item } if format!("{item:?}").contains("done")
        )),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(AgentEvent::RunCompleted { .. })),
        "{events:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 4, "model call count");
}
