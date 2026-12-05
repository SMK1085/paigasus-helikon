//! SMA-871 — a model turn that calls a tool under `ToolChoice::None` never runs the call.
//! The run fails with `AgentError::ToolCallsForbidden`.

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;

use common::{MockModel, MockTool};
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, CancellationToken, FinishReason, HookRegistry, Item,
    LlmAgent, MemorySession, ModelEvent, ModelSettings, RunContext, RunError, RunResultStreaming,
    Session, SessionEvent, SessionRecorder, Tool, ToolChoice, TracerHandle,
};

fn stop_call(text: Option<&str>) -> Vec<ModelEvent> {
    let mut script = Vec::new();
    if let Some(text) = text {
        script.push(ModelEvent::Usage {
            input_tokens: 3,
            output_tokens: 1,
            cached_input_tokens: None,
            cache_creation_input_tokens: None,
            reasoning_tokens: None,
        });
        script.push(ModelEvent::TokenDelta { text: text.into() });
    }
    script.push(ModelEvent::ToolCallDelta {
        call_id: "c1".into(),
        name: Some("search".into()),
        args_delta: "{}".into(),
    });
    script.push(ModelEvent::Finish {
        reason: FinishReason::Stop,
    });
    script
}

fn agent_for(script: Vec<ModelEvent>) -> (impl Agent<()>, Arc<MockTool>) {
    let tool = MockTool::new("search", serde_json::json!({}));
    let mut settings = ModelSettings::new();
    settings.tool_choice = Some(ToolChoice::None);
    let agent = LlmAgent::builder::<()>()
        .name("root")
        .shared_model(MockModel::with_scripts(vec![script]))
        .shared_tool(Arc::clone(&tool) as Arc<dyn Tool<()>>)
        .model_settings(settings)
        .build();
    (agent, tool)
}

async fn run_error(agent: &impl Agent<()>) -> RunError {
    let ctx = RunContext::ephemeral(());
    let failure = ctx.failure_handle();
    let stream = agent
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap();
    RunResultStreaming::with_failure(stream, failure)
        .collect()
        .await
        .expect_err("the run must fail")
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn registered_tool_does_not_run_under_tool_choice_none() {
    let (agent, tool) = agent_for(stop_call(None));
    let err = run_error(&agent).await;
    assert!(tool.invocations().is_empty());
    match err {
        RunError::Agent(AgentError::ToolCallsForbidden { tool_names, .. }) => {
            assert_eq!(tool_names, vec!["search".to_string()]);
        }
        other => panic!("expected ToolCallsForbidden, got {other:?}"),
    }
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn events_end_with_run_failed_and_no_tool_call_item() {
    let (agent, tool) = agent_for(stop_call(Some("x")));
    let ctx = RunContext::ephemeral(());
    let events: Vec<AgentEvent> = agent
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    assert!(tool.invocations().is_empty());
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolCallItem { .. })),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(AgentEvent::RunFailed { .. })),
        "{events:?}"
    );
    let usage = events
        .iter()
        .position(|e| matches!(e, AgentEvent::ModelUsage { .. }))
        .expect("a ModelUsage event");
    let message = events
        .iter()
        .position(|e| matches!(e, AgentEvent::MessageOutput { .. }))
        .expect("a MessageOutput event");
    assert!(usage < message, "{events:?}");
    assert!(message < events.len() - 1, "{events:?}");
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn refused_call_is_not_recorded_in_the_session() {
    let (agent, _tool) = agent_for(stop_call(None));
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

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
// The mock does not record requests, so the check reads the tool-result event instead.
#[tokio::test]
async fn unknown_tool_without_tools_does_not_run_and_continues() {
    let model = MockModel::with_scripts(vec![
        vec![
            ModelEvent::ToolCallDelta {
                call_id: "c1".into(),
                name: Some("x".into()),
                args_delta: "{}".into(),
            },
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
    let agent = LlmAgent::builder::<()>()
        .name("root")
        .shared_model(model)
        .build();
    let ctx = RunContext::ephemeral(());
    let events: Vec<AgentEvent> = agent
        .run(ctx, AgentInput::from_user_text("go"))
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
        events.iter().any(|e| match e {
            AgentEvent::MessageOutput { item, .. } => format!("{item:?}").contains("done"),
            _ => false,
        }),
        "{events:?}"
    );
    assert!(
        events.iter().any(|e| match e {
            AgentEvent::ToolOutputItem {
                item: Item::ToolResult { content, .. },
            } => format!("{content:?}").contains("unknown tool: x"),
            _ => false,
        }),
        "{events:?}"
    );
}
