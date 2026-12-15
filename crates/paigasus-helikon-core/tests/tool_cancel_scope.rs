//! SMA-874: one `ToolContext` for each call. A tool that cancels its own token
//! must not cancel the sub-run of a sibling `AgentAsTool` call.

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use common::MockModel;
use paigasus_helikon_core::{
    Agent, AgentAsTool, AgentInput, ContentPart, FinishReason, Hook, HookDecision, HookEvent, Item,
    LlmAgent, ModelEvent, RunConfig, RunContext,
};
use paigasus_helikon_deferral_testkit::RequestLog;

/// Cancels the token of the run it is attached to, on the first event.
struct CancelOnRunStart;

#[async_trait]
impl Hook<()> for CancelOnRunStart {
    async fn on_event(&self, ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::OnRunStart) {
            ctx.cancel().cancel();
        }
        HookDecision::Allow
    }
}

fn text_turn(text: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::TokenDelta { text: text.into() },
        ModelEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]
}

/// The text of the `ToolResult` item with `call_id`.
fn result_for(items: &[Item], id: &str) -> String {
    items
        .iter()
        .find_map(|i| match i {
            Item::ToolResult {
                call_id, content, ..
            } if call_id == id => Some(
                content
                    .iter()
                    .filter_map(|p| match p {
                        ContentPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no tool result for {id}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_as_tool_cancel_does_not_reach_sibling_sub_run() {
    let canceller = LlmAgent::builder::<()>()
        .name("canceller")
        .description("cancels its own run token")
        .shared_model(MockModel::with_scripts(vec![text_turn("never")]))
        .hook(CancelOnRunStart)
        .build();
    let worker = LlmAgent::builder::<()>()
        .name("worker")
        .description("answers")
        .shared_model(MockModel::with_scripts(vec![text_turn("worker-output")]))
        .build();

    let call = |id: &str, name: &str| ModelEvent::ToolCallDelta {
        call_id: id.into(),
        name: Some(name.into()),
        args_delta: r#"{"input":"go"}"#.into(),
    };
    let parent_model = RequestLog::with_scripts(vec![
        vec![
            call("p1", "canceller"),
            call("p2", "worker"),
            ModelEvent::Finish {
                reason: FinishReason::ToolCalls,
            },
        ],
        text_turn("done"),
    ]);
    let parent = LlmAgent::builder::<()>()
        .name("parent")
        .shared_model(Arc::clone(&parent_model))
        .tool(AgentAsTool::new(canceller).with_name("canceller"))
        .tool(AgentAsTool::new(worker).with_name("worker"))
        .build();

    let ctx = RunContext::ephemeral(()).with_run_config(
        RunConfig::new().with_parallel_tool_call_limit(std::num::NonZeroUsize::new(1).unwrap()),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        use futures_util::StreamExt as _;
        parent
            .run(ctx, AgentInput::from_user_text("go"))
            .await
            .expect("run starts")
            .collect::<Vec<_>>()
            .await
    })
    .await
    .expect("the run did not hang");

    let requests = parent_model.requests();
    assert_eq!(requests.len(), 2, "the parent loop continues");
    let msgs = &requests[1].messages;
    assert!(
        result_for(msgs, "p1").contains("sub-agent run was cancelled"),
        "positive control: the canceller sub-run is cancelled"
    );
    assert_eq!(
        result_for(msgs, "p2"),
        "worker-output",
        "the sibling sub-run saw the cancel of another call"
    );
}
