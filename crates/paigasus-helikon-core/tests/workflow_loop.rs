//! SMA-325 — LoopAgent: escalate exits; exhaustion fails.

#[path = "common/mod.rs"]
mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use common::{msg_and_complete, EscalatingTool, MockAgent, MockModel};
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, FinishReason, LlmAgent, LoopAgent, ModelEvent,
    RunContext, RunError, RunResultStreaming, Tool,
};

fn ctx() -> RunContext<()> {
    RunContext::ephemeral(())
}

#[tokio::test]
async fn escalate_stops_after_that_iteration() {
    let counter = Arc::new(AtomicUsize::new(0));
    let c = counter.clone();
    let worker = MockAgent::new("worker", move |ctx| {
        let n = c.fetch_add(1, Ordering::SeqCst) + 1;
        if n >= 2 {
            ctx.actions().escalate();
        }
        msg_and_complete("worker", &format!("iter {n}"), 0)
    });
    let la = LoopAgent::new("loop", "until escalate", 5).then(worker);

    let result = RunResultStreaming::new(
        la.run(ctx(), AgentInput::from_user_text("go"))
            .await
            .unwrap(),
    )
    .collect()
    .await
    .unwrap();

    let runs = result
        .events
        .iter()
        .filter(|e| matches!(e, AgentEvent::AgentUpdated { agent } if agent == "worker"))
        .count();
    assert_eq!(runs, 2, "escalate on iteration 2 → exactly 2 runs");
    assert!(result
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::RunCompleted { .. })));
    assert!(!result
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::RunFailed { .. })));
}

#[tokio::test]
async fn exhausting_max_iterations_fails() {
    let worker = MockAgent::new("worker", |_| msg_and_complete("worker", "again", 0));
    let la = LoopAgent::new("loop", "never escalates", 3).then(worker);

    let ctx = ctx();
    let failure = ctx.failure_handle();
    let err = RunResultStreaming::with_failure(
        la.run(ctx, AgentInput::from_user_text("go")).await.unwrap(),
        failure,
    )
    .collect()
    .await
    .expect_err("exhausted");

    match err {
        RunError::Agent(AgentError::MaxIterationsExceeded { max }) => assert_eq!(max, 3),
        other => panic!("expected MaxIterationsExceeded, got {other:?}"),
    }
}

#[tokio::test]
async fn escalate_from_real_tool_stops_the_loop() {
    // The looped agent: turn 1 calls the "done" tool (which escalates); turn 2
    // emits final text.
    let worker = LlmAgent::builder::<()>()
        .name("worker")
        .description("does one unit of work")
        .shared_model(MockModel::with_scripts(vec![
            vec![
                ModelEvent::ToolCallDelta {
                    call_id: "c1".to_owned(),
                    name: Some("done".to_owned()),
                    args_delta: "{}".to_owned(),
                },
                ModelEvent::Finish {
                    reason: FinishReason::ToolCalls,
                },
            ],
            vec![
                ModelEvent::TokenDelta {
                    text: "finished".to_owned(),
                },
                ModelEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ],
        ]))
        .shared_tool(EscalatingTool::new("done") as Arc<dyn Tool<()>>)
        .build();

    let la = LoopAgent::new("refine", "loop until the tool escalates", 5).then(worker);

    let result = RunResultStreaming::new(
        la.run(ctx(), AgentInput::from_user_text("go"))
            .await
            .unwrap(),
    )
    .collect()
    .await
    .unwrap();

    let worker_runs = result
        .events
        .iter()
        .filter(|e| matches!(e, AgentEvent::AgentUpdated { agent } if agent == "worker"))
        .count();
    assert_eq!(
        worker_runs, 1,
        "tool escalate stops after the first iteration"
    );
    assert!(result
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::RunCompleted { .. })));
    assert!(!result
        .events
        .iter()
        .any(|e| matches!(e, AgentEvent::RunFailed { .. })));
}

#[tokio::test]
async fn loop_agent_rejects_resolutions() {
    let runs = Arc::new(AtomicUsize::new(0));
    let r = runs.clone();
    let child = MockAgent::new("child", move |_| {
        r.fetch_add(1, Ordering::SeqCst);
        msg_and_complete("child", "ran", 0)
    });
    let la = LoopAgent::new("loop", "", 3).then(child);
    let input = AgentInput::from_user_text("x")
        .with_resolution("d1", paigasus_helikon_core::ToolResolution::Approved);
    let events: Vec<AgentEvent> =
        futures_util::StreamExt::collect(la.run(ctx(), input).await.unwrap()).await;
    assert!(matches!(
        events.last(),
        Some(AgentEvent::RunFailed { error }) if error == "this agent cannot resume deferred calls"
    ));
    assert_eq!(runs.load(Ordering::SeqCst), 0, "no child ran");
}

#[tokio::test]
async fn cancelled_child_ends_loop_with_no_terminal() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let t = token.clone();
    let runs = Arc::new(AtomicUsize::new(0));
    let r = runs.clone();
    let child = MockAgent::new("child", move |_| {
        r.fetch_add(1, Ordering::SeqCst);
        t.cancel();
        vec![common::assistant_msg("child", "partial")]
    });
    let la = LoopAgent::new("loop", "", 3).then(child);
    let events: Vec<AgentEvent> = futures_util::StreamExt::collect(
        la.run(
            RunContext::ephemeral(()).with_cancel(token),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap(),
    )
    .await;
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event"
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1, "exactly one iteration ran");
}

#[tokio::test]
async fn cancel_after_child_terminal_starts_no_next_child() {
    let (n1, n2) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (a, b) = (n1.clone(), n2.clone());
    let c1 = MockAgent::new("c1", move |ctx| {
        a.fetch_add(1, Ordering::SeqCst);
        ctx.cancel().cancel();
        msg_and_complete("c1", "A", 0)
    });
    let c2 = MockAgent::new("c2", move |_| {
        b.fetch_add(1, Ordering::SeqCst);
        msg_and_complete("c2", "B", 0)
    });
    let la = LoopAgent::new("loop", "", 3).then(c1).then(c2);
    let events: Vec<AgentEvent> = futures_util::StreamExt::collect(
        la.run(ctx(), AgentInput::from_user_text("go"))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(n1.load(Ordering::SeqCst), 1);
    assert_eq!(n2.load(Ordering::SeqCst), 0);
    assert_eq!(common::agent_updated_names(&events), ["c1"]);
    assert!(!events.iter().any(AgentEvent::is_terminal));
}

/// Goal 9: a cancel during the last iteration keeps the loop's own terminal.
#[tokio::test]
async fn cancel_after_last_iteration_still_ends_max_iterations() {
    let child = MockAgent::new("child", |ctx| {
        ctx.cancel().cancel();
        msg_and_complete("child", "A", 0)
    });
    let la = LoopAgent::new("loop", "", 1).then(child);
    let events: Vec<AgentEvent> = futures_util::StreamExt::collect(
        la.run(ctx(), AgentInput::from_user_text("go"))
            .await
            .unwrap(),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(AgentEvent::RunFailed { error })
            if *error == AgentError::MaxIterationsExceeded { max: 1 }.to_string()
    ));
}

#[tokio::test]
async fn consumer_cancel_on_agent_updated_starts_no_loop_child() {
    let runs = Arc::new(AtomicUsize::new(0));
    let r = runs.clone();
    let child = MockAgent::new("child", move |_| {
        r.fetch_add(1, Ordering::SeqCst);
        msg_and_complete("child", "A", 0)
    });
    let la = LoopAgent::new("loop", "", 3).then(child);
    let token = paigasus_helikon_core::CancellationToken::new();
    let stream = la
        .run(
            RunContext::ephemeral(()).with_cancel(token.clone()),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap();
    let events = common::collect_cancel_on_agent_updated(stream, &token).await;
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert!(!events.iter().any(AgentEvent::is_terminal));
}
