//! A `GraphAgent` under a cancel and a timeout through `TokioRunner`
//! (SMA-997). Node `a` starts a tool round whose tools never return. Node `b`
//! can only answer after `a`'s tool started, so the round of `b`, and then the
//! successor `c`, arrive while `a` holds the floor and wait in the queue. The
//! stored session must keep each round together: `a`'s round is closed with
//! synthetic results, and the queued events come after it.

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use paigasus_helikon_core::{
    AgentInput, CancellationToken, FinishReason, GraphAgent, Hook, HookDecision, HookEvent,
    HookRegistry, LlmAgent, ModelEvent, ParallelAgent, RunConfig, RunContext, RunError,
    RunInterrupt, Runner, Tool, ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_tokio::TokioRunner;
use tokio::sync::Notify;

use common::{
    gated_agent, hanging_agent, interrupt_text, last_failure, run_with_cancel, run_with_timeout,
    streamed_with_cancel, streamed_with_timeout, text_agent, Fixture, GatedModel, MockModel,
};

/// The labels stored for spec 16 and 17.
const EXPECTED: [&str; 10] = [
    "msg:a:a-head",
    "call:a_1",
    "call:a_2",
    "res:a_1:cancel",
    "res:a_2:cancel",
    "msg:b:b-head",
    "call:b_1",
    "res:b_1",
    "msg:b:b-text",
    "msg:c:c-text",
];

/// The `a` round of the nested tests, closed with synthetic results.
const A_ROUND: [&str; 5] = [
    "msg:a:a-head",
    "call:a_1",
    "call:a_2",
    "res:a_1:cancel",
    "res:a_2:cancel",
];

/// The finished round of `b`.
const B_ROUND: [&str; 3] = ["msg:b:b-head", "call:b_1", "res:b_1"];

/// A tool (name `"ok"`) that returns at once.
struct ReturnAtOnce {
    schema: serde_json::Value,
}

#[async_trait]
impl Tool<()> for ReturnAtOnce {
    fn name(&self) -> &str {
        "ok"
    }
    fn description(&self) -> &str {
        "returns at once"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(serde_json::json!({"ok": true})))
    }
}

/// Node `b`: after the gate opens, one tool round (`b-head`, call `b_1`), then
/// the answer `b-text`.
fn gated_round_agent(gate: &Arc<Notify>) -> LlmAgent<(), GatedModel> {
    let model = GatedModel::new(
        gate.clone(),
        vec![
            vec![
                ModelEvent::TokenDelta {
                    text: "b-head".into(),
                },
                ModelEvent::ToolCallDelta {
                    call_id: "b_1".into(),
                    name: Some("ok".into()),
                    args_delta: "{}".into(),
                },
                ModelEvent::Finish {
                    reason: FinishReason::ToolCalls,
                },
            ],
            vec![
                ModelEvent::TokenDelta {
                    text: "b-text".into(),
                },
                ModelEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ],
        ],
    );
    let tool = ReturnAtOnce {
        schema: serde_json::json!({"type": "object"}),
    };
    let mut agent = text_agent(model, vec![Arc::new(tool) as Arc<dyn Tool<()>>]);
    agent.name = "b".into();
    agent
}

/// Node `c`: answers `c-text` at once.
fn successor_agent() -> LlmAgent<(), MockModel> {
    let model = MockModel::with_scripts(vec![vec![
        ModelEvent::TokenDelta {
            text: "c-text".into(),
        },
        ModelEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]]);
    let mut agent = text_agent(model, Vec::new());
    agent.name = "c".into();
    agent
}

/// The graph of spec 16 and 17: `a` hangs in its tool round, `b` runs after
/// `a`'s tool started, and `c` runs after `b`.
fn graph_on(gate: &Arc<Notify>) -> GraphAgent<()> {
    GraphAgent::builder()
        .name("g")
        .node("a", hanging_agent("a", "a-head", ["a_1", "a_2"], gate))
        .node("b", gated_round_agent(gate))
        .node("c", successor_agent())
        .edge("b", "c")
        .build()
        .unwrap()
}

fn flat_graph() -> GraphAgent<()> {
    graph_on(&Arc::new(Notify::new()))
}

/// Spec 18: the graph of `graph_on` in a `ParallelAgent` branch, next to the
/// gated branch `d`.
fn graph_in_parallel() -> ParallelAgent<()> {
    let gate = Arc::new(Notify::new());
    ParallelAgent::new("par", "")
        .branch("g", graph_on(&gate))
        .branch("d", gated_agent("d", "d-text", &gate))
}

/// Spec 18: a `ParallelAgent` (the hanging `a` and the gated `d`) as a graph
/// node, next to the chain `b -> c`.
fn parallel_in_graph() -> GraphAgent<()> {
    let gate = Arc::new(Notify::new());
    let inner = ParallelAgent::new("p", "")
        .branch("a", hanging_agent("a", "a-head", ["a_1", "a_2"], &gate))
        .branch("d", gated_agent("d", "d-text", &gate));
    GraphAgent::builder()
        .name("g")
        .node("p", inner)
        .node("b", gated_round_agent(&gate))
        .node("c", successor_agent())
        .edge("b", "c")
        .build()
        .unwrap()
}

/// The fixture of the nested tests: each gated chain ends before the cancel.
fn nested_fixture() -> Fixture {
    Fixture::new(&["c", "d"])
}

/// Spec 18 assertions: each round is one block with no label of another owner
/// inside, each expected label is stored once, and `c` comes after `b`.
fn assert_nested_rounds(labels: &[String]) {
    for block in [&A_ROUND[..], &B_ROUND[..]] {
        assert!(
            labels.windows(block.len()).any(|w| w == block),
            "the round {block:?} must be one block: {labels:?}"
        );
    }
    let messages = ["msg:b:b-text", "msg:c:c-text", "msg:d:d-text"];
    let at = |label: &str| {
        let found: Vec<usize> = labels
            .iter()
            .enumerate()
            .filter(|(_, l)| *l == label)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(found.len(), 1, "{label} must be stored once: {labels:?}");
        found[0]
    };
    for label in A_ROUND.iter().chain(&B_ROUND).chain(&messages) {
        at(label);
    }
    assert!(
        at("res:b_1") < at("msg:b:b-text") && at("msg:b:b-text") < at("msg:c:c-text"),
        "the events of b come in order, and before the events of c: {labels:?}"
    );
    assert_eq!(
        labels.len(),
        A_ROUND.len() + B_ROUND.len() + messages.len(),
        "no other label is stored: {labels:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_cancel_stores_the_sibling_rounds() {
    let fx = Fixture::new(&["c"]);
    let res = run_with_cancel(&flat_graph(), &fx).await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(fx.labels().await, EXPECTED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_cancel_stores_the_sibling_rounds_streamed() {
    let fx = Fixture::new(&["c"]);
    let events = streamed_with_cancel(&flat_graph(), &fx).await;
    assert_eq!(last_failure(&events), "run cancelled");
    assert_eq!(fx.labels().await, EXPECTED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_timeout_stores_the_sibling_rounds() {
    let fx = Fixture::new(&["c"]);
    let res = run_with_timeout(&flat_graph(), &fx).await;
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    assert!(fx.seen("c"), "c must stop before the deadline");
    assert_eq!(fx.labels().await, EXPECTED);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_timeout_stores_the_sibling_rounds_streamed() {
    let fx = Fixture::new(&["c"]);
    let events = streamed_with_timeout(&flat_graph(), &fx).await;
    assert_eq!(
        last_failure(&events),
        interrupt_text(RunInterrupt::TimedOut)
    );
    assert!(fx.seen("c"), "c must stop before the deadline");
    assert_eq!(fx.labels().await, EXPECTED);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_in_parallel_cancel_keeps_every_round_together() {
    let fx = nested_fixture();
    let res = run_with_cancel(&graph_in_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_nested_rounds(&fx.labels().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_in_parallel_timeout_keeps_every_round_together() {
    let fx = nested_fixture();
    let res = run_with_timeout(&graph_in_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    assert!(fx.seen("c"), "c must stop before the deadline");
    assert!(fx.seen("d"), "d must stop before the deadline");
    assert_nested_rounds(&fx.labels().await);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_in_graph_cancel_keeps_every_round_together() {
    let fx = nested_fixture();
    let res = run_with_cancel(&parallel_in_graph(), &fx).await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_nested_rounds(&fx.labels().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_in_graph_timeout_keeps_every_round_together() {
    let fx = nested_fixture();
    let res = run_with_timeout(&parallel_in_graph(), &fx).await;
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    assert!(fx.seen("c"), "c must stop before the deadline");
    assert!(fx.seen("d"), "d must stop before the deadline");
    assert_nested_rounds(&fx.labels().await);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

/// A hook that fires the caller token in `OnRunComplete` and then never
/// returns.
struct CancelInRunComplete(CancellationToken);

#[async_trait]
impl Hook<()> for CancelInRunComplete {
    async fn on_event(&self, _ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::OnRunComplete) {
            self.0.cancel();
            std::future::pending::<()>().await;
        }
        HookDecision::Allow
    }
}

/// The cancel comes after the last node gave `RunCompleted`, while that node
/// still waits. The result of the run does not change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn graph_cancel_after_the_last_run_completed_is_completed() {
    let caller = CancellationToken::new();
    let mut hooks = HookRegistry::new();
    hooks.push(Arc::new(CancelInRunComplete(caller.clone())) as Arc<dyn Hook<()>>);
    let ctx = RunContext::ephemeral(())
        .with_hooks(hooks)
        .with_cancel(caller.clone());
    let graph = GraphAgent::builder()
        .name("g")
        .node("c", successor_agent())
        .build()
        .unwrap();

    let res = tokio::time::timeout(
        Duration::from_secs(5),
        TokioRunner.run(
            &graph,
            ctx,
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("the run must end");

    assert!(caller.is_cancelled(), "the hook fired the token");
    let output = res.expect("the run is Completed").final_output;
    assert_eq!(output, "c-text");
}
