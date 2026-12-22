//! GraphAgent integration tests (SMA-333).

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;

use common::{
    assert_per_branch_order, assert_rounds_contiguous, call_ev, collect_within_5s, four_messages,
    label, labels, long_round, msg_and_complete, open_round, owner_seq_items,
    owner_seq_with_updates, projected_items, result_ev, short_round, usage_total, MockAgent,
};
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, ContentPart, FinishReason, GraphAgent,
    GraphBuildError, Item, LlmAgent, ModelEvent, ParallelAgent, RunContext, RunResultStreaming,
};
use tokio::sync::Notify;

fn node_agent(name: &str, reply: &str) -> LlmAgent<(), common::MockModel> {
    LlmAgent::builder::<()>()
        .name(name)
        .description(format!("node {name}"))
        .shared_model(common::MockModel::with_scripts(vec![vec![
            ModelEvent::TokenDelta {
                text: reply.to_owned(),
            },
            ModelEvent::Finish {
                reason: FinishReason::Stop,
            },
        ]]))
        .instructions("test")
        .build()
}

#[test]
fn graph_build_rejects_cycle() {
    let err = GraphAgent::builder()
        .name("g")
        .node("a", node_agent("a", "x"))
        .node("b", node_agent("b", "x"))
        .edge("a", "b")
        .edge("b", "a")
        .build()
        .unwrap_err();
    assert!(matches!(err, GraphBuildError::Cycle(nodes) if nodes.contains(&"a".to_owned())));
}

#[test]
fn graph_build_rejects_unknown_edge_endpoint() {
    let err = GraphAgent::builder()
        .name("g")
        .node("a", node_agent("a", "x"))
        .edge("a", "ghost")
        .build()
        .unwrap_err();
    assert!(matches!(err, GraphBuildError::UnknownNode(n) if n == "ghost"));
}

#[test]
fn graph_build_rejects_duplicate_node_and_empty() {
    let err = GraphAgent::builder()
        .name("g")
        .node("a", node_agent("a", "x"))
        .node("a", node_agent("a", "x"))
        .build()
        .unwrap_err();
    assert!(matches!(err, GraphBuildError::DuplicateNode(n) if n == "a"));
    let err = GraphAgent::<()>::builder().name("g").build().unwrap_err();
    assert!(matches!(err, GraphBuildError::Empty));
}

fn failing_agent(name: &str) -> LlmAgent<(), common::MockModel> {
    // MockModel with zero scripts: the first `invoke` call errors, so the
    // node's run fails (surfaces as a `RunFailed` event, not a start error).
    LlmAgent::builder::<()>()
        .name(name)
        .description("fails")
        .shared_model(common::MockModel::with_scripts(vec![]))
        .instructions("test")
        .build()
}

#[tokio::test]
async fn graph_diamond_runs_in_dependency_order() {
    // a → b, a → c, b → d, c → d ; d is the single sink.
    let graph = GraphAgent::builder()
        .name("diamond")
        .node("a", node_agent("a", "A-out"))
        .node("b", node_agent("b", "B-out"))
        .node("c", node_agent("c", "C-out"))
        .node("d", node_agent("d", "D-final"))
        .edge("a", "b")
        .edge("a", "c")
        .edge("b", "d")
        .edge("c", "d")
        .build()
        .unwrap();

    let ctx: RunContext<()> = RunContext::ephemeral(());
    let state = ctx.state().clone();
    let stream = graph
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap();
    let result = RunResultStreaming::new(stream).collect().await.unwrap();

    assert_eq!(result.final_output, "D-final"); // single sink: verbatim
    assert_eq!(state.get("a"), Some(serde_json::json!("A-out")));
    assert_eq!(state.get("d"), Some(serde_json::json!("D-final")));

    // A simple chain shows nodes only start once their sole predecessor
    // completed: check the `AgentUpdated` order.
    let ctx: RunContext<()> = RunContext::ephemeral(());
    let graph2 = GraphAgent::builder()
        .name("chain")
        .node("first", node_agent("first", "1"))
        .node("second", node_agent("second", "2"))
        .edge("first", "second")
        .build()
        .unwrap();
    let events: Vec<AgentEvent> = graph2
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    let order: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::AgentUpdated { agent } => Some(agent.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(order, vec!["first".to_owned(), "second".to_owned()]);
}

#[tokio::test]
async fn graph_multi_sink_merges_deterministically() {
    // a → b, a → c ; sinks b and c.
    let graph = GraphAgent::builder()
        .name("fanout")
        .node("a", node_agent("a", "A"))
        .node("b", node_agent("b", "B"))
        .node("c", node_agent("c", "C"))
        .edge("a", "b")
        .edge("a", "c")
        .build()
        .unwrap();
    let ctx: RunContext<()> = RunContext::ephemeral(());
    let result = RunResultStreaming::new(
        graph
            .run(ctx, AgentInput::from_user_text("go"))
            .await
            .unwrap(),
    )
    .collect()
    .await
    .unwrap();
    assert_eq!(result.final_output, r#"{"b":"B","c":"C"}"#);
}

#[tokio::test]
async fn graph_failure_skips_descendants_but_completes_independent_branch() {
    // bad → child ; solo is independent.
    let graph = GraphAgent::builder()
        .name("partial")
        .node("bad", failing_agent("bad"))
        .node("child", node_agent("child", "never"))
        .node("solo", node_agent("solo", "solo-out"))
        .edge("bad", "child")
        .build()
        .unwrap();
    let ctx: RunContext<()> = RunContext::ephemeral(());
    let state = ctx.state().clone();
    let err = RunResultStreaming::new(
        graph
            .run(ctx, AgentInput::from_user_text("go"))
            .await
            .unwrap(),
    )
    .collect()
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("bad"), "failed node named: {msg}");
    assert!(msg.contains("child"), "skipped node named: {msg}");
    assert_eq!(state.get("solo"), Some(serde_json::json!("solo-out"))); // independent branch ran
    assert_eq!(state.get("child"), None); // descendant skipped
}

#[tokio::test]
async fn graph_duplicate_edge_declaration_runs_dependent_node_exactly_once() {
    // The chain still runs "b" (and only once) despite the doubled edge
    // declaration — locks in the builder's edge dedup (Task 3 review minor).
    let graph = GraphAgent::builder()
        .name("chain-dup")
        .node("a", node_agent("a", "A-out"))
        .node("b", node_agent("b", "B-out"))
        .edge("a", "b")
        .edge("a", "b")
        .build()
        .unwrap();
    let ctx: RunContext<()> = RunContext::ephemeral(());
    let state = ctx.state().clone();
    let events: Vec<AgentEvent> = graph
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    let updates_for_b = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::AgentUpdated { agent } if agent == "b"))
        .count();
    assert_eq!(updates_for_b, 1, "b must be scheduled exactly once");
    assert_eq!(state.get("b"), Some(serde_json::json!("B-out")));
}

#[tokio::test]
async fn graph_agent_rejects_resolutions() {
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r = runs.clone();
    let child = common::MockAgent::new("child", move |_| {
        r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        vec![]
    });
    let graph = GraphAgent::builder()
        .name("g")
        .node("child", child)
        .build()
        .unwrap();
    let input = AgentInput::from_user_text("x")
        .with_resolution("d1", paigasus_helikon_core::ToolResolution::Approved);
    let ctx: RunContext<()> = RunContext::ephemeral(());
    let events: Vec<AgentEvent> = graph.run(ctx, input).await.unwrap().collect().await;
    assert!(matches!(
        events.last(),
        Some(AgentEvent::RunFailed { error }) if error == "this agent cannot resume deferred calls"
    ));
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no child ran"
    );
}

#[tokio::test]
async fn cancelled_node_ends_graph_with_no_terminal() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let b_runs = Arc::new(AtomicUsize::new(0));
    let r = b_runs.clone();
    let g = GraphAgent::builder()
        .name("g")
        .node(
            "a",
            common::MockAgent::new("a", |ctx| {
                ctx.cancel().cancel();
                vec![common::assistant_msg("a", "partial")]
            }),
        )
        .node(
            "b",
            common::MockAgent::new("b", move |_| {
                r.fetch_add(1, Ordering::SeqCst);
                vec![common::assistant_msg("b", "partial")]
            }),
        )
        .edge("a", "b")
        .build()
        .unwrap();
    let events: Vec<AgentEvent> = g
        .run(RunContext::ephemeral(()), AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event"
    );
    assert_eq!(b_runs.load(Ordering::SeqCst), 0, "b did not run");
}

// This test depends on three facts. `SelectAll` polls the node streams in FIFO
// order. The node `cut` is declared before `done`. The stream of `cut` yields
// fewer events than the stream of `done`. So the end marker of `cut` comes
// before the `RunCompleted` of `done`. Two checks stop `succ`: the end-marker
// check of `cut` and the start check of `succ`. If the order changes, only the
// start check stops `succ`. A `futures-util` update can change the poll order.
#[tokio::test]
async fn cancelled_root_stops_graph_before_sibling_successor_starts() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let s_runs = Arc::new(AtomicUsize::new(0));
    let r = s_runs.clone();
    let g = GraphAgent::builder()
        .name("g")
        .node(
            "cut",
            common::MockAgent::new("cut", |_| vec![common::assistant_msg("cut", "partial")]),
        )
        .node(
            "done",
            common::MockAgent::new("done", |ctx| {
                ctx.cancel().cancel();
                common::msg_and_complete("done", "ok", 0)
            }),
        )
        .node(
            "succ",
            common::MockAgent::new("succ", move |_| {
                r.fetch_add(1, Ordering::SeqCst);
                common::msg_and_complete("succ", "ok", 0)
            }),
        )
        .edge("done", "succ")
        .build()
        .unwrap();
    let events: Vec<AgentEvent> = g
        .run(RunContext::ephemeral(()), AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event"
    );
    assert_eq!(s_runs.load(Ordering::SeqCst), 0, "successor did not run");
}

#[tokio::test]
async fn cancel_after_node_terminal_starts_no_successor() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let b_runs = Arc::new(AtomicUsize::new(0));
    let r = b_runs.clone();
    let g = GraphAgent::builder()
        .name("g")
        .node(
            "a",
            common::MockAgent::new("a", |ctx| {
                ctx.cancel().cancel();
                common::msg_and_complete("a", "ok", 0)
            }),
        )
        .node(
            "b",
            common::MockAgent::new("b", move |_| {
                r.fetch_add(1, Ordering::SeqCst);
                common::msg_and_complete("b", "ok", 0)
            }),
        )
        .edge("a", "b")
        .build()
        .unwrap();
    let events: Vec<AgentEvent> = g
        .run(RunContext::ephemeral(()), AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(b_runs.load(Ordering::SeqCst), 0, "b did not run");
    assert_eq!(common::agent_updated_names(&events), ["a"]);
    assert!(!events.iter().any(AgentEvent::is_terminal));
}

#[tokio::test]
async fn consumer_cancel_on_agent_updated_starts_no_node() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let runs = Arc::new(AtomicUsize::new(0));
    let r = runs.clone();
    let g = GraphAgent::builder()
        .name("g")
        .node(
            "a",
            common::MockAgent::new("a", move |_| {
                r.fetch_add(1, Ordering::SeqCst);
                common::msg_and_complete("a", "ok", 0)
            }),
        )
        .build()
        .unwrap();
    let token = paigasus_helikon_core::CancellationToken::new();
    let stream = g
        .run(
            RunContext::ephemeral(()).with_cancel(token.clone()),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap();
    let events = common::collect_cancel_on_agent_updated(stream, &token).await;
    assert_eq!(runs.load(Ordering::SeqCst), 0, "a did not run");
    assert!(!events.iter().any(AgentEvent::is_terminal));
}

// --- SMA-997: the tool round of each node stays together ---

/// One step of a `Script` node stream.
#[derive(Clone)]
enum Step {
    /// Yield these events.
    Emit(Vec<AgentEvent>),
    /// Send the signal. The consumer of the stream took all events before this
    /// step.
    Signal(Arc<Notify>),
    /// Wait for the signal.
    Wait(Arc<Notify>),
}

/// An agent that does its steps in order. Signals fix the order of the events
/// of two nodes.
struct Script {
    name: &'static str,
    steps: Vec<Step>,
}

impl Script {
    fn new(name: &'static str, steps: Vec<Step>) -> Self {
        Self { name, steps }
    }

    /// Yield `first`, send `open`, wait for `gate`, then yield `rest`.
    fn gate(
        name: &'static str,
        first: Vec<AgentEvent>,
        open: &Arc<Notify>,
        gate: &Arc<Notify>,
        rest: Vec<AgentEvent>,
    ) -> Self {
        Self::new(
            name,
            vec![
                Step::Emit(first),
                Step::Signal(open.clone()),
                Step::Wait(gate.clone()),
                Step::Emit(rest),
            ],
        )
    }

    /// Wait for `signal`, then yield `events`.
    fn after(name: &'static str, signal: &Arc<Notify>, events: Vec<AgentEvent>) -> Self {
        Self::new(name, vec![Step::Wait(signal.clone()), Step::Emit(events)])
    }
}

#[async_trait::async_trait]
impl Agent<()> for Script {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "does its steps in order"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        let steps = self.steps.clone();
        Ok(Box::pin(async_stream::stream! {
            for step in steps {
                match step {
                    Step::Emit(events) => {
                        for ev in events {
                            yield ev;
                        }
                    }
                    Step::Signal(signal) => signal.notify_one(),
                    Step::Wait(signal) => signal.notified().await,
                }
            }
        }))
    }
}

/// An agent whose `run` sends `signal` and then gives an error.
struct FailStart {
    signal: Arc<Notify>,
}

#[async_trait::async_trait]
impl Agent<()> for FailStart {
    fn name(&self) -> &str {
        "e"
    }
    fn description(&self) -> &str {
        "cannot start"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        self.signal.notify_one();
        Err(AgentError::Other(anyhow::anyhow!("e cannot start")))
    }
}

/// A node that sends `signal` in its `run` and then completes with one message.
fn signalling_node(name: &'static str, signal: &Arc<Notify>) -> MockAgent<()> {
    let signal = signal.clone();
    MockAgent::new(name, move |_| {
        signal.notify_one();
        msg_and_complete(name, name, 0)
    })
}

fn updated_at(events: &[AgentEvent], name: &str) -> usize {
    events
        .iter()
        .position(|e| matches!(e, AgentEvent::AgentUpdated { agent } if agent == name))
        .unwrap_or_else(|| panic!("no AgentUpdated of {name}: {events:#?}"))
}

fn label_at(events: &[AgentEvent], want: &str) -> usize {
    events
        .iter()
        .position(|e| label(e).as_deref() == Some(want))
        .unwrap_or_else(|| panic!("no {want}: {events:#?}"))
}

const A_LONG: [&str; 5] = ["msg:a:a head", "call:a_1", "call:a_2", "res:a_1", "res:a_2"];
const B_LONG: [&str; 5] = ["msg:b:b head", "call:b_1", "call:b_2", "res:b_1", "res:b_2"];
const B_FOUR: [&str; 4] = ["msg:b:b1", "msg:b:b2", "msg:b:b3", "msg:b:b4"];

fn graph_a_and_b() -> GraphAgent<()> {
    GraphAgent::builder()
        .name("g")
        .node("a", MockAgent::new("a", |_| long_round("a")))
        .node("b", MockAgent::new("b", |_| four_messages()))
        .build()
        .unwrap()
}

#[tokio::test]
async fn graph_node_round_is_not_split_by_a_sibling() {
    let events = collect_within_5s(&graph_a_and_b(), RunContext::ephemeral(())).await;

    assert_rounds_contiguous(&owner_seq_with_updates(&events));
    assert_per_branch_order(&events, "a", &A_LONG);
    assert_per_branch_order(&events, "b", &B_FOUR);
    assert!(matches!(
        events.last(),
        Some(AgentEvent::RunCompleted { .. })
    ));
}

#[tokio::test]
async fn graph_recorded_log_keeps_each_round_together() {
    let events = collect_within_5s(&graph_a_and_b(), RunContext::ephemeral(())).await;

    let items = projected_items("g", &events);
    assert_rounds_contiguous(&owner_seq_items(&items));
    let results: Vec<(&str, &str)> = items
        .iter()
        .filter_map(|item| match item {
            Item::ToolResult { call_id, content } => match content.as_slice() {
                [ContentPart::Text { text }] => Some((call_id.as_str(), text.as_str())),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(results, [("a_1", "out a_1"), ("a_2", "out a_2")]);
}

#[tokio::test]
async fn graph_successor_events_wait_for_the_open_round() {
    let open = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "a",
            Script::gate(
                "a",
                open_round("a"),
                &open,
                &gate,
                vec![
                    result_ev("a_1"),
                    result_ev("a_2"),
                    AgentEvent::RunCompleted {
                        usage: usage_total(1),
                    },
                ],
            ),
        )
        .node(
            "p",
            Script::after("p", &open, msg_and_complete("p", "p", 0)),
        )
        .node("s", signalling_node("s", &gate))
        .edge("p", "s")
        .build()
        .unwrap();

    // The run ends only if `s` starts while the round of `a` is open.
    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_rounds_contiguous(&owner_seq_with_updates(&events));
    let update_s = updated_at(&events, "s");
    assert!(update_s > label_at(&events, "res:a_2"), "{events:#?}");
    assert!(label_at(&events, "msg:p:p") < update_s, "{events:#?}");
    assert!(update_s < label_at(&events, "msg:s:s"), "{events:#?}");
}

#[tokio::test]
async fn graph_in_parallel_branch_keeps_the_outer_floor() {
    let open = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let queued = Arc::new(Notify::new());
    // The order is: `a` yields its head, `b` yields all its events, `p`
    // completes, `s` starts and opens the gate of `a`.
    let inner = GraphAgent::builder()
        .name("g")
        .node(
            "a",
            Script::gate(
                "a",
                vec![
                    AgentEvent::RunStarted {
                        agent: "a".to_owned(),
                    },
                    AgentEvent::ModelUsage {
                        usage: usage_total(1),
                    },
                    common::assistant_msg("a", "a head"),
                ],
                &open,
                &gate,
                vec![
                    call_ev("a_1"),
                    result_ev("a_1"),
                    AgentEvent::RunCompleted {
                        usage: usage_total(1),
                    },
                ],
            ),
        )
        .node(
            "p",
            Script::after("p", &queued, msg_and_complete("p", "p", 0)),
        )
        .node("s", signalling_node("s", &gate))
        .edge("p", "s")
        .build()
        .unwrap();
    let b = Script::new(
        "b",
        vec![
            Step::Wait(open.clone()),
            Step::Emit(four_messages()),
            Step::Signal(queued.clone()),
        ],
    );
    let outer = ParallelAgent::new("par", "").add(inner).add(b);

    let events = collect_within_5s(&outer, RunContext::ephemeral(())).await;

    let got = labels(&events);
    let head = got.iter().position(|l| l == "msg:a:a head").unwrap();
    assert_eq!(
        got.get(head + 1).map(String::as_str),
        Some("call:a_1"),
        "{got:?}"
    );
    assert_rounds_contiguous(&owner_seq_with_updates(&events));
    assert_per_branch_order(&events, "b", &B_FOUR);
}

#[tokio::test]
async fn parallel_as_graph_node_keeps_every_round_together() {
    let par = ParallelAgent::new("par", "")
        .add(MockAgent::new("a1", |_| short_round("a1")))
        .add(MockAgent::new("a2", |_| short_round("a2")));
    let graph = GraphAgent::builder()
        .name("g")
        .node("par", par)
        .node("b", MockAgent::new("b", |_| long_round("b")))
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_rounds_contiguous(&owner_seq_with_updates(&events));
    assert_per_branch_order(&events, "a1", &["msg:a1:a1 head", "call:a1_1", "res:a1_1"]);
    assert_per_branch_order(&events, "a2", &["msg:a2:a2 head", "call:a2_1", "res:a2_1"]);
    assert_per_branch_order(&events, "b", &B_LONG);
}

#[tokio::test]
async fn graph_as_graph_node_keeps_every_round_together() {
    let inner = GraphAgent::builder()
        .name("inner")
        .node("a1", MockAgent::new("a1", |_| short_round("a1")))
        .node("a2", MockAgent::new("a2", |_| short_round("a2")))
        .build()
        .unwrap();
    let graph = GraphAgent::builder()
        .name("g")
        .node("inner", inner)
        .node("b", MockAgent::new("b", |_| long_round("b")))
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_rounds_contiguous(&owner_seq_with_updates(&events));
    assert_per_branch_order(&events, "a1", &["msg:a1:a1 head", "call:a1_1", "res:a1_1"]);
    assert_per_branch_order(&events, "a2", &["msg:a2:a2 head", "call:a2_1", "res:a2_1"]);
    assert_per_branch_order(&events, "b", &B_LONG);
}

#[tokio::test]
async fn graph_nodes_with_equal_call_ids_keep_their_rounds() {
    fn round(owner: &str) -> Vec<AgentEvent> {
        vec![
            AgentEvent::ModelUsage {
                usage: usage_total(1),
            },
            common::assistant_msg(owner, &format!("{owner} head")),
            call_ev("x_1"),
            call_ev("x_2"),
            result_ev("x_1"),
            result_ev("x_2"),
            AgentEvent::RunCompleted {
                usage: usage_total(1),
            },
        ]
    }
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", MockAgent::new("a", |_| round("a")))
        .node("b", MockAgent::new("b", |_| round("b")))
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    let got = labels(&events);
    let calls = ["call:x_1", "call:x_2", "res:x_1", "res:x_2"];
    let mut heads = Vec::new();
    for chunk in got[..10].chunks(5) {
        heads.push(chunk[0].as_str());
        assert_eq!(chunk[1..], calls, "{got:?}");
    }
    heads.sort_unstable();
    assert_eq!(heads, ["msg:a:a head", "msg:b:b head"], "{got:?}");
}

#[tokio::test]
async fn graph_failed_node_with_open_call_is_closed_in_the_queue() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let d_runs = Arc::new(AtomicUsize::new(0));
    let r = d_runs.clone();
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", MockAgent::new("a", |_| long_round("a")))
        .node(
            "f",
            MockAgent::new("f", |_| {
                let mut events = open_round("f");
                events.push(AgentEvent::RunFailed {
                    error: "f broke".to_owned(),
                });
                events
            }),
        )
        .node(
            "d",
            MockAgent::new("d", move |_| {
                r.fetch_add(1, Ordering::SeqCst);
                msg_and_complete("d", "d", 0)
            }),
        )
        .edge("f", "d")
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_rounds_contiguous(&owner_seq_with_updates(&events));
    let got = labels(&events);
    let call = got.iter().position(|l| l == "call:f_2").unwrap();
    assert_eq!(
        got[call + 1..call + 3],
        ["cancelled:f_1", "cancelled:f_2"],
        "{got:?}"
    );
    let Some(AgentEvent::RunFailed { error }) = events.last() else {
        panic!("the last event is not RunFailed: {events:#?}");
    };
    assert!(error.contains(r#"["f"] failed"#), "{error}");
    assert!(error.contains(r#"skipped downstream: ["d"]"#), "{error}");
    assert_eq!(d_runs.load(Ordering::SeqCst), 0, "d did not run");
}

#[tokio::test]
async fn graph_start_error_while_the_floor_is_held() {
    let open = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "a",
            Script::gate(
                "a",
                open_round("a"),
                &open,
                &gate,
                vec![
                    result_ev("a_1"),
                    result_ev("a_2"),
                    AgentEvent::RunCompleted {
                        usage: usage_total(1),
                    },
                ],
            ),
        )
        .node(
            "p",
            Script::after("p", &open, msg_and_complete("p", "p", 0)),
        )
        .node(
            "e",
            FailStart {
                signal: gate.clone(),
            },
        )
        .edge("p", "e")
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_rounds_contiguous(&owner_seq_with_updates(&events));
    assert_per_branch_order(&events, "a", &A_LONG);
    let Some(AgentEvent::RunFailed { error }) = events.last() else {
        panic!("the last event is not RunFailed: {events:#?}");
    };
    assert!(error.contains("e cannot start"), "{error}");
}

#[tokio::test]
async fn graph_queued_deltas_come_out_without_a_cancel() {
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", MockAgent::new("a", |_| long_round("a")))
        .node(
            "b",
            MockAgent::new("b", |_| {
                let mut events: Vec<AgentEvent> = (0..200)
                    .map(|_| AgentEvent::TokenDelta {
                        text: "x".to_owned(),
                    })
                    .collect();
                events.push(common::assistant_msg("b", "b done"));
                events.push(AgentEvent::RunCompleted {
                    usage: usage_total(0),
                });
                events
            }),
        )
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    let deltas = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::TokenDelta { .. }))
        .count();
    assert_eq!(deltas, 200);
}
