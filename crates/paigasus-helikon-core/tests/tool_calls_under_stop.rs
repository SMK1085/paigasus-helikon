//! SMA-878 — on a CallingModel turn the items decide: a complete tool call runs when the turn ends with FinishReason::Stop.

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;

use common::{noop_run_context, MockModel, MockTool};
use paigasus_helikon_core::{
    Agent, AgentEvent, AgentInput, FinishReason, LlmAgent, ModelEvent, RunResultStreaming, Tool,
};

fn call(call_id: &str, args: &str) -> ModelEvent {
    ModelEvent::ToolCallDelta {
        call_id: call_id.into(),
        name: Some("search".into()),
        args_delta: args.into(),
    }
}

fn stop() -> ModelEvent {
    ModelEvent::Finish {
        reason: FinishReason::Stop,
    }
}

fn agent_for(scripts: Vec<Vec<ModelEvent>>) -> (impl Agent<()>, Arc<MockTool>) {
    let tool = MockTool::new("search", serde_json::json!({}));
    let agent = LlmAgent::builder::<()>()
        .name("root")
        .shared_model(MockModel::with_scripts(scripts))
        .shared_tool(Arc::clone(&tool) as Arc<dyn Tool<()>>)
        .build();
    (agent, tool)
}

fn final_script() -> Vec<ModelEvent> {
    vec![
        ModelEvent::TokenDelta {
            text: "done".into(),
        },
        stop(),
    ]
}

#[tokio::test]
async fn stop_turn_runs_its_tool_call() {
    let (agent, tool) = agent_for(vec![
        vec![call("c1", r#"{"q":"rust"}"#), stop()],
        final_script(),
    ]);
    let stream = agent
        .run(noop_run_context::<()>(), AgentInput::from_user_text("hi"))
        .await
        .unwrap();
    let result = RunResultStreaming::new(stream).collect().await.unwrap();
    assert_eq!(result.final_output, "done");
    let invocations = tool.invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].0, serde_json::json!({"q": "rust"}));
    assert!(matches!(
        result.events.last(),
        Some(AgentEvent::RunCompleted { .. })
    ));
}

#[tokio::test]
async fn stop_turn_runs_parallel_tool_calls() {
    let (agent, tool) = agent_for(vec![
        vec![
            call("c1", r#"{"q":"a"}"#),
            call("c2", r#"{"q":"b"}"#),
            stop(),
        ],
        final_script(),
    ]);
    let stream = agent
        .run(noop_run_context::<()>(), AgentInput::from_user_text("hi"))
        .await
        .unwrap();
    let result = RunResultStreaming::new(stream).collect().await.unwrap();
    assert_eq!(result.final_output, "done");
    let mut args: Vec<String> = tool
        .invocations()
        .iter()
        .map(|(v, _)| v.to_string())
        .collect();
    args.sort();
    assert_eq!(
        args,
        vec![r#"{"q":"a"}"#.to_string(), r#"{"q":"b"}"#.to_string()]
    );
}
