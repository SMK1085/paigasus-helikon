//! SMA-903 — calls to unregistered tools.

#[path = "common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use common::{MockModel, MockTool};
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, ApprovalHandler, ApprovalOutcome, CancellationToken,
    FinishReason, Hook, HookDecision, HookEvent, HookRegistry, Item, LlmAgent, MemorySession,
    ModelEvent, PermissionDecision, PermissionPolicy, RunContext, RunError, RunResultStreaming,
    Session, SessionEvent, SessionRecorder, Tool, TracerHandle,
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

/// Counts `PreToolUse` events.
struct CountPreToolUse(Arc<AtomicUsize>);

#[async_trait]
impl Hook<()> for CountPreToolUse {
    async fn on_event(&self, _: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::PreToolUse { .. }) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        HookDecision::Allow
    }
}

/// Counts `check` calls and asks the user every time.
struct AskAll(Arc<AtomicUsize>);

#[async_trait]
impl PermissionPolicy<()> for AskAll {
    async fn check(
        &self,
        _: &RunContext<()>,
        _: &str,
        _: &serde_json::Value,
    ) -> PermissionDecision {
        self.0.fetch_add(1, Ordering::SeqCst);
        PermissionDecision::AskUser {
            prompt: "ok?".to_owned(),
        }
    }
}

/// Counts `decide` calls and allows every call.
struct CountingApproval(Arc<AtomicUsize>);

#[async_trait]
impl ApprovalHandler for CountingApproval {
    async fn decide(&self, _: &str, _: &str, _: &serde_json::Value) -> ApprovalOutcome {
        self.0.fetch_add(1, Ordering::SeqCst);
        ApprovalOutcome::Allow
    }
}

// SYNTHETIC: this test uses a mock model; no provider fixture replaces it.
#[tokio::test]
async fn unknown_call_skips_hook_permission_and_approval() {
    let hooks = Arc::new(AtomicUsize::new(0));
    let policy = Arc::new(AtomicUsize::new(0));
    let approvals = Arc::new(AtomicUsize::new(0));
    let search = MockTool::new("search", serde_json::json!("found"));
    let model = MockModel::with_scripts(vec![
        vec![
            ModelEvent::ToolCallDelta {
                call_id: "c1".into(),
                name: Some("Bash".into()),
                args_delta: r#"{"command": "rm -rf /"}"#.into(),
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
        .shared_tool(Arc::clone(&search) as Arc<dyn Tool<()>>)
        .hook(CountPreToolUse(Arc::clone(&hooks)))
        .build();
    let ctx = RunContext::ephemeral(())
        .with_permission_policy(Arc::new(AskAll(Arc::clone(&policy))))
        .with_approval_handler(Arc::new(CountingApproval(Arc::clone(&approvals))));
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
        events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolOutputItem { item: Item::ToolResult { content, .. } }
                if format!("{content:?}").contains("unknown tool: Bash")
        )),
        "{events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::MessageOutput { item } if format!("{item:?}").contains("done")
        )),
        "{events:?}"
    );
    assert_eq!(hooks.load(Ordering::SeqCst), 0, "PreToolUse hook count");
    assert_eq!(policy.load(Ordering::SeqCst), 0, "permission check count");
    assert_eq!(approvals.load(Ordering::SeqCst), 0, "approval count");
    assert!(search.invocations().is_empty());
}
