//! SMA-903 — calls to unregistered tools.

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;

use common::MockModel;
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, CancellationToken, FinishReason, HookRegistry,
    LlmAgent, MemorySession, ModelEvent, RunContext, RunError, RunResultStreaming, Session,
    SessionEvent, SessionRecorder, TracerHandle,
};

/// One model script: a call to the tool `x`, then `Stop`. The model holds one
/// script only, so a second model call fails with "no more scripted responses".
fn call_x() -> Vec<ModelEvent> {
    vec![
        ModelEvent::ToolCallDelta {
            call_id: "c1".into(),
            name: Some("x".into()),
            args_delta: "{}".into(),
        },
        ModelEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]
}

fn no_tools_agent() -> impl Agent<()> {
    LlmAgent::builder::<()>()
        .name("root")
        .shared_model(MockModel::with_scripts(vec![call_x()]))
        .build()
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn no_tools_agent_fails_on_a_tool_call() {
    let agent = no_tools_agent();
    let ctx = RunContext::ephemeral(());
    let failure = ctx.failure_handle();
    let stream = agent
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap();
    let err = RunResultStreaming::with_failure(stream, failure)
        .collect()
        .await
        .expect_err("the run must fail");
    match err {
        RunError::Agent(AgentError::ToolCallsWithoutTools { tool_names, .. }) => {
            assert_eq!(tool_names, vec!["x".to_string()]);
        }
        other => panic!("expected ToolCallsWithoutTools, got {other:?}"),
    }
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn no_tools_agent_emits_run_failed_and_no_tool_output() {
    let agent = no_tools_agent();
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
    assert!(
        !events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolCallItem { .. } | AgentEvent::ToolOutputItem { .. }
        )),
        "{events:?}"
    );
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn no_tools_refused_call_is_not_recorded_in_the_session() {
    let agent = no_tools_agent();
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
    assert!(
        !log.iter().any(|e| matches!(
            e,
            SessionEvent::ToolCalled { .. } | SessionEvent::ToolReturned { .. }
        )),
        "{log:?}"
    );
}
