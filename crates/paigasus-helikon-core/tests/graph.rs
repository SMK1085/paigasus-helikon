//! GraphAgent integration tests (SMA-333).

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;

use common::{
    agent_with_a_tool_round, as_a_branch, assert_cut_rounds_have_their_paths,
    assert_no_delta_after_a_cancel_on_a_marker, assert_no_delta_and_the_round_of_b,
    assert_per_branch_order, assert_rounds_contiguous, assert_the_open_call_closes_at_its_path,
    assistant_msg, at_path, call_ev, closing_a, collect_within_5s, four_messages, hanging,
    is_delta, label, label_at, labels, long_round, merge_with_a_failed_child, msg_and_complete,
    open_round, owner_seq_items, owner_seq_with_updates, projected_items, result_ev, short_round,
    token_delta, twenty_deltas, two_cut_rounds, usage_total, with_paths, AlwaysReady,
    CancelThenPauseOnce, CancelWhenParked, Kind, MockAgent, ParkedAgent, PendingStopHook, Script,
    Step, StopCounter, DRAIN_BOUND, QUIET_BOUND,
};
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, CancellationToken, ContentPart, FinishReason,
    GraphAgent, GraphBuildError, Hook, HookDecision, HookEvent, HookRegistry, Item, LlmAgent,
    ModelEvent, ParallelAgent, RunContext, RunResultStreaming,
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
// before the `RunCompleted` of `done`. The end-marker check of `cut` then goes
// to the cancel path. The drain of the cancel path takes the `RunCompleted` of
// `done` and releases `succ`, but the cancel path starts no node. If the order
// changes, the start check of `succ` stops `succ` and goes to the same cancel
// path. A `futures-util` update can change the poll order.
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
    let seq = owner_seq_items(&items);
    assert_rounds_contiguous(&seq);
    // The round check skips a result with no open call, so check that the log
    // holds the full round of `a`.
    let round_a: Vec<Kind> = seq
        .into_iter()
        .filter(|(owner, _)| owner == "a")
        .map(|(_, kind)| kind)
        .collect();
    assert_eq!(
        round_a,
        [
            Kind::Msg,
            Kind::Call("a_1".to_owned()),
            Kind::Call("a_2".to_owned()),
            Kind::Result("a_1".to_owned()),
            Kind::Result("a_2".to_owned()),
        ]
    );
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
    assert_eq!(got.len(), 11, "{got:?}");
    assert_eq!(got[10], r#"msg:g:{"a":"a head","b":"b head"}"#, "{got:?}");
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
    let open = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let mut f_events = open_round("f");
    f_events.push(AgentEvent::RunFailed {
        error: "f broke".to_owned(),
    });
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", closing_a(&open, &gate))
        // `f` runs and ends while `a` holds the floor.
        .node(
            "f",
            Script::new(
                "f",
                vec![
                    Step::Wait(open.clone()),
                    Step::Emit(f_events),
                    Step::Signal(gate.clone()),
                ],
            ),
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
    let mut want = A_LONG.to_vec();
    want.extend([
        "msg:f:f head",
        "call:f_1",
        "call:f_2",
        "cancelled:f_1",
        "cancelled:f_2",
    ]);
    assert_eq!(labels(&events), want);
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
    let open = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let mut b_events = vec![token_delta(); 200];
    b_events.push(common::assistant_msg("b", "b done"));
    b_events.push(AgentEvent::RunCompleted {
        usage: usage_total(0),
    });
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", closing_a(&open, &gate))
        // `b` gives all its events while `a` holds the floor.
        .node(
            "b",
            Script::new(
                "b",
                vec![
                    Step::Wait(open.clone()),
                    Step::Emit(b_events),
                    Step::Signal(gate.clone()),
                ],
            ),
        )
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    let is_delta = |e: &AgentEvent| matches!(e, AgentEvent::TokenDelta { .. });
    assert_eq!(events.iter().filter(|e| is_delta(e)).count(), 200);
    let first = events.iter().position(is_delta).unwrap();
    assert!(first > label_at(&events, "res:a_2"), "{events:#?}");
}

#[tokio::test]
async fn graph_one_poll_returns_after_a_bounded_run_of_queued_events() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let given = Arc::new(AtomicUsize::new(0));
    let graph = hanging_a_and_always_ready_b(AlwaysReady::new(&given));
    let mut stream = graph
        .run(RunContext::ephemeral(()), AgentInput::from_user_text("go"))
        .await
        .unwrap();

    // Poll by hand: each poll must give control back after a bounded number
    // of queued events of `b`.
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut events = Vec::new();
    let mut max_step = 0;
    let mut pendings = 0;
    for _ in 0..1000 {
        let before = given.load(Ordering::SeqCst);
        let polled = stream.poll_next_unpin(&mut cx);
        max_step = max_step.max(given.load(Ordering::SeqCst) - before);
        match polled {
            std::task::Poll::Ready(Some(ev)) => events.push(ev),
            std::task::Poll::Ready(None) => break,
            std::task::Poll::Pending => pendings += 1,
        }
    }

    assert!(max_step > 0, "`b` ran");
    assert!(
        max_step <= 2 * QUIET_BOUND,
        "one poll took {max_step} events of b"
    );
    assert!(pendings > 0, "the stream gave control back with Pending");
    assert_eq!(
        labels(&events),
        A_CLOSED[..3],
        "a holds the floor; the deltas of b wait"
    );
}

// --- SMA-997: a cancel flushes the queue of the graph ---

/// The open round of `a`, closed with synthetic results.
const A_CLOSED: [&str; 5] = [
    "msg:a:a head",
    "call:a_1",
    "call:a_2",
    "cancelled:a_1",
    "cancelled:a_2",
];

/// The flushed sequence: the closed round of `a`, then the message of `b`.
const FLUSHED: [&str; 6] = [
    "msg:a:a head",
    "call:a_1",
    "call:a_2",
    "cancelled:a_1",
    "cancelled:a_2",
    "msg:b:B",
];

/// `A_CLOSED`, then the message of `p`.
const A_CLOSED_THEN_P: [&str; 6] = [
    "msg:a:a head",
    "call:a_1",
    "call:a_2",
    "cancelled:a_1",
    "cancelled:a_2",
    "msg:p:p",
];

/// `b` waits for `open`, gives its message, fires the token and completes.
fn cancelling_b(open: &Arc<Notify>) -> Script {
    let mut events = msg_and_complete("b", "B", 0);
    let tail = events.split_off(events.len() - 1);
    Script::new(
        "b",
        vec![
            Step::Wait(open.clone()),
            Step::Emit(events),
            Step::Cancel,
            Step::Emit(tail),
        ],
    )
}

/// `a` hangs in an open round. `b` starts after `a` holds the floor, because
/// its predecessor `p` waits for `a`. `p` gives no message.
fn hanging_a_and_always_ready_b(b: AlwaysReady) -> GraphAgent<()> {
    let open = Arc::new(Notify::new());
    GraphAgent::builder()
        .name("g")
        .node("a", hanging("a", &[&open]))
        .node(
            "p",
            Script::after(
                "p",
                &open,
                vec![AgentEvent::RunCompleted {
                    usage: usage_total(0),
                }],
            ),
        )
        .node("b", b)
        .edge("p", "b")
        .build()
        .unwrap()
}

/// An agent whose `run` fires the token and then never returns.
struct HangingStart;

#[async_trait::async_trait]
impl Agent<()> for HangingStart {
    fn name(&self) -> &str {
        "s"
    }
    fn description(&self) -> &str {
        "fires the token, then its start hangs"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        ctx.cancel().cancel();
        std::future::pending().await
    }
}

/// A hook that cancels the run when each agent of the list stopped.
struct CancelAfterStops(std::sync::Mutex<Vec<&'static str>>);

impl CancelAfterStops {
    fn new(agents: &[&'static str]) -> Self {
        Self(std::sync::Mutex::new(agents.to_vec()))
    }
}

#[async_trait::async_trait]
impl Hook<()> for CancelAfterStops {
    async fn on_event(&self, ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if let HookEvent::OnSubagentStop { agent } = event {
            let mut left = self.0.lock().unwrap();
            if let Some(at) = left.iter().position(|a| a == agent) {
                left.remove(at);
                if left.is_empty() {
                    ctx.cancel().cancel();
                }
            }
        }
        HookDecision::Allow
    }
}

fn ctx_with_hooks(hooks: Vec<Arc<dyn Hook<()>>>) -> RunContext<()> {
    let mut registry = HookRegistry::<()>::new();
    for hook in hooks {
        registry.push(hook);
    }
    RunContext::ephemeral(()).with_hooks(registry)
}

/// A node `name` that counts its runs, and the counter.
fn counting(name: &'static str) -> (MockAgent<()>, Arc<std::sync::atomic::AtomicUsize>) {
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r = runs.clone();
    let agent = MockAgent::new(name, move |_| {
        r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        msg_and_complete(name, name, 0)
    });
    (agent, runs)
}

fn assert_did_not_run(runs: &std::sync::atomic::AtomicUsize) {
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the successor did not run"
    );
}

#[track_caller]
fn assert_no_terminal(events: &[AgentEvent]) {
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event; the last event: {:?}",
        events.last()
    );
}

#[tokio::test]
async fn graph_cancel_flushes_the_queue_without_a_runner() {
    let open = Arc::new(Notify::new());
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", hanging("a", &[&open]))
        .node("b", cancelling_b(&open))
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_eq!(labels(&events), FLUSHED);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_cancel_while_a_successor_start_hangs_flushes_the_queue() {
    let open = Arc::new(Notify::new());
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", hanging("a", &[&open]))
        .node(
            "p",
            Script::after("p", &open, msg_and_complete("p", "p", 0)),
        )
        .node("s", HangingStart)
        .edge("p", "s")
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_eq!(labels(&events), A_CLOSED_THEN_P);
    assert!(
        updated_at(&events, "s") > label_at(&events, "msg:p:p"),
        "{events:#?}"
    );
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_cancel_at_the_start_check_flushes_the_queue() {
    let open = Arc::new(Notify::new());
    let (s, s_runs) = counting("s");
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", hanging("a", &[&open]))
        .node(
            "p",
            Script::after("p", &open, msg_and_complete("p", "p", 0)),
        )
        .node("s", s)
        .edge("p", "s")
        .build()
        .unwrap();
    let ctx = ctx_with_hooks(vec![Arc::new(CancelAfterStops::new(&["p"]))]);

    let events = collect_within_5s(&graph, ctx).await;

    assert_eq!(labels(&events), A_CLOSED_THEN_P);
    assert_did_not_run(&s_runs);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_cut_node_with_an_open_call_is_closed() {
    let open = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "a",
            Script::gate("a", open_round("a"), &open, &gate, Vec::new()),
        )
        .node(
            "b",
            Script::new(
                "b",
                vec![
                    Step::Wait(open.clone()),
                    Step::Emit(msg_and_complete("b", "B", 0)),
                    Step::Cancel,
                    Step::Signal(gate.clone()),
                ],
            ),
        )
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_eq!(labels(&events), FLUSHED);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_slow_stop_hook_does_not_block_the_flush() {
    let open = Arc::new(Notify::new());
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", hanging("a", &[&open]))
        .node("b", cancelling_b(&open))
        .build()
        .unwrap();
    let after = StopCounter::default();
    let ctx = ctx_with_hooks(vec![Arc::new(PendingStopHook), Arc::new(after.clone())]);

    let events = collect_within_5s(&graph, ctx).await;

    assert_eq!(labels(&events), FLUSHED);
    assert_eq!(
        after.stops(),
        ["b"],
        "the hook after the interrupted one fires once, after the flush"
    );
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_successor_released_in_the_drain_does_not_start() {
    let token = CancellationToken::new();
    let (s, s_runs) = counting("s");
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "p",
            CancelThenPauseOnce {
                name: "p".to_owned(),
                token: token.clone(),
            },
        )
        .node("s", s)
        .edge("p", "s")
        .build()
        .unwrap();

    let stops = StopCounter::default();
    let ctx = ctx_with_hooks(vec![Arc::new(stops.clone())]).with_cancel(token);

    let events = collect_within_5s(&graph, ctx).await;

    assert_did_not_run(&s_runs);
    assert_eq!(common::agent_updated_names(&events), ["p"]);
    assert_eq!(
        stops.stops(),
        ["p"],
        "a node that ends in the drain fires its stop hook"
    );
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_hanging_last_start_gives_no_terminal() {
    let graph = GraphAgent::builder()
        .name("g")
        .node("p", MockAgent::new("p", |_| msg_and_complete("p", "p", 0)))
        .node("s", HangingStart)
        .edge("p", "s")
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_no_terminal(&events);
    assert_eq!(
        labels(&events),
        ["msg:p:p"],
        "no message with an empty text"
    );
}

#[tokio::test]
async fn graph_hanging_stop_hook_of_a_predecessor_gives_no_terminal() {
    let (s, s_runs) = counting("s");
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "p",
            Script::new(
                "p",
                vec![Step::Cancel, Step::Emit(msg_and_complete("p", "p", 0))],
            ),
        )
        .node("s", s)
        .edge("p", "s")
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, ctx_with_hooks(vec![Arc::new(PendingStopHook)])).await;

    assert_did_not_run(&s_runs);
    assert_eq!(labels(&events), ["msg:p:p"]);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_cancel_after_the_last_run_completed_still_completes() {
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "a",
            Script::new(
                "a",
                vec![
                    Step::Cancel,
                    Step::Emit(msg_and_complete("a", "A", 0)),
                    Step::Hang,
                ],
            ),
        )
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    let [.., message, last] = events.as_slice() else {
        panic!("too few events: {events:#?}");
    };
    assert_eq!(label(message).as_deref(), Some("msg:g:A"), "{events:#?}");
    assert!(
        matches!(last, AgentEvent::RunCompleted { .. }),
        "{events:#?}"
    );
}

#[tokio::test]
async fn graph_cancel_with_a_failed_node_that_ended_gives_run_failed() {
    let (d, d_runs) = counting("d");
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "f",
            Script::new(
                "f",
                vec![
                    Step::Cancel,
                    Step::Emit(vec![AgentEvent::RunFailed {
                        error: "f broke".to_owned(),
                    }]),
                ],
            ),
        )
        .node("d", d)
        .edge("f", "d")
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    let Some(AgentEvent::RunFailed { error }) = events.last() else {
        panic!("the last event is not RunFailed: {events:#?}");
    };
    assert!(error.contains(r#"["f"] failed"#), "{error}");
    assert!(error.contains(r#"skipped downstream: ["d"]"#), "{error}");
    assert_did_not_run(&d_runs);
}

/// One node `f` that fires the token and gives a message. The cancel drain then
/// takes `tail` and the end of the stream.
fn graph_that_ends_in_the_drain(tail: Vec<AgentEvent>) -> GraphAgent<()> {
    GraphAgent::builder()
        .name("g")
        .node(
            "f",
            Script::new(
                "f",
                vec![
                    Step::Cancel,
                    Step::Emit(vec![common::assistant_msg("f", "partial")]),
                    Step::Pause,
                    Step::Emit(tail),
                ],
            ),
        )
        .build()
        .unwrap()
}

#[tokio::test]
async fn graph_node_that_fails_in_the_drain_gives_run_failed() {
    let graph = graph_that_ends_in_the_drain(vec![AgentEvent::RunFailed {
        error: "f broke".to_owned(),
    }]);

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    let Some(AgentEvent::RunFailed { error }) = events.last() else {
        panic!("the last event is not RunFailed: {events:#?}");
    };
    assert!(error.contains(r#"["f"] failed"#), "{error}");
}

#[tokio::test]
async fn graph_node_that_is_cut_in_the_drain_gives_no_terminal() {
    let graph = graph_that_ends_in_the_drain(Vec::new());

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_eq!(labels(&events), ["msg:f:partial"]);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_node_that_fails_after_the_cancel_gives_no_terminal() {
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "f",
            Script::new(
                "f",
                vec![
                    Step::Cancel,
                    Step::Emit(vec![common::assistant_msg("f", "partial")]),
                    Step::Sleep(std::time::Duration::from_millis(50)),
                    Step::Emit(vec![AgentEvent::RunFailed {
                        error: "f broke".to_owned(),
                    }]),
                ],
            ),
        )
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_eq!(labels(&events), ["msg:f:partial"]);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_flush_drops_the_deltas_and_keeps_the_round() {
    let open = Arc::new(Notify::new());
    let mut b_events = vec![token_delta(); 5000];
    b_events.push(AgentEvent::ReasoningDelta {
        text: "r".to_owned(),
    });
    b_events.push(AgentEvent::ToolCallDelta {
        call_id: "b_1".to_owned(),
        name: None,
        args_delta: "{".to_owned(),
    });
    // No `RunStarted`: it is the first event of `short_round`.
    b_events.extend(short_round("b").into_iter().skip(1));
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", hanging("a", &[&open]))
        .node(
            "b",
            Script::new(
                "b",
                vec![Step::Wait(open.clone()), Step::Emit(b_events), Step::Cancel],
            ),
        )
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    let deltas = events.iter().filter(|e| is_delta(e)).count();
    assert_eq!(deltas, 0, "the flush holds no delta");
    let mut want = A_CLOSED.to_vec();
    want.extend(["msg:b:b head", "call:b_1", "res:b_1"]);
    assert_eq!(labels(&events), want);
    assert_no_terminal(&events);
}

/// `b` queues more deltas than a runner takes after a cancel, then a finished
/// round, while `a` holds the floor. Then `a` does `rest`.
fn graph_with_a_large_queue(rest: Vec<Step>) -> GraphAgent<()> {
    let open = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let mut a_steps = vec![
        Step::Emit(open_round("a")),
        Step::Signal(open.clone()),
        Step::Wait(gate.clone()),
    ];
    a_steps.extend(rest);
    let mut b_events = vec![token_delta(); DRAIN_BOUND + 1000];
    b_events.extend(short_round("b").into_iter().skip(1));
    GraphAgent::builder()
        .name("g")
        .node("a", Script::new("a", a_steps))
        .node(
            "b",
            Script::new(
                "b",
                vec![Step::Wait(open), Step::Emit(b_events), Step::Signal(gate)],
            ),
        )
        .build()
        .unwrap()
}

#[tokio::test]
async fn graph_cancel_during_a_large_yield_drops_the_other_deltas() {
    let graph = graph_with_a_large_queue(vec![Step::Emit(vec![
        result_ev("a_1"),
        result_ev("a_2"),
        AgentEvent::RunCompleted {
            usage: usage_total(1),
        },
    ])]);
    let token = CancellationToken::new();
    let mut stream = graph
        .run(
            RunContext::ephemeral(()).with_cancel(token.clone()),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap();

    // `res:a_2` releases the queue of `b`. The token fires while the graph
    // yields that queue.
    let collect = async {
        let mut events = Vec::new();
        while let Some(ev) = stream.next().await {
            if label(&ev).as_deref() == Some("res:a_2") {
                token.cancel();
            }
            events.push(ev);
        }
        events
    };
    let events = tokio::time::timeout(std::time::Duration::from_secs(5), collect)
        .await
        .expect("the stream ends within 5 s");

    assert_no_delta_and_the_round_of_b(&events);
}

// The token fires in the same poll that gives the last result of `a`. The
// merge loop polls the nodes first, so it takes the result before it sees the
// cancel, and the result releases the queue of `b`.
#[tokio::test]
async fn graph_cancel_in_the_poll_of_the_last_result_drops_the_deltas() {
    let graph = graph_with_a_large_queue(vec![
        Step::Emit(vec![result_ev("a_1")]),
        Step::Cancel,
        Step::Emit(vec![result_ev("a_2")]),
        Step::Hang,
    ]);

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_no_delta_and_the_round_of_b(&events);
    assert_no_terminal(&events);
}

// The floor is free, so each delta of `b` reaches the yield of the merge loop.
// After the cancel the loop skips it. A skipped event must count as no output.
#[tokio::test]
async fn graph_skipped_deltas_do_not_hide_a_cancel() {
    let token = CancellationToken::new();
    let given = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let graph = GraphAgent::builder()
        .name("g")
        .node("b", AlwaysReady::new(&given).cancel_at(100, &token))
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(()).with_cancel(token)).await;

    let n = given.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        n <= 100 + QUIET_BOUND + DRAIN_BOUND + 16,
        "the graph saw the cancel only after {n} events of b"
    );
    let deltas = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::TokenDelta { .. }))
        .count();
    // Item 1 is `RunStarted`. The token fires in the poll that gives item 100.
    assert_eq!(deltas, 98, "no delta comes out after the cancel");
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_always_ready_node_does_not_hide_a_cancel() {
    let token = CancellationToken::new();
    let given = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let graph = hanging_a_and_always_ready_b(AlwaysReady::new(&given).cancel_at(100, &token));

    let events = collect_within_5s(&graph, RunContext::ephemeral(()).with_cancel(token)).await;

    let n = given.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        n <= 100 + QUIET_BOUND + DRAIN_BOUND + 16,
        "the graph saw the cancel only after {n} events of b"
    );
    assert_eq!(labels(&events), A_CLOSED);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_in_graph_cancel_keeps_every_round_together() {
    let open_a2 = Arc::new(Notify::new());
    let open_b = Arc::new(Notify::new());
    let inner = GraphAgent::builder()
        .name("in")
        .node("a1", hanging("a1", &[&open_a2, &open_b]))
        .node("a2", Script::after("a2", &open_a2, short_round("a2")))
        .build()
        .unwrap();
    let graph = GraphAgent::builder()
        .name("g")
        .node("in", inner)
        .node("b", Script::after("b", &open_b, short_round("b")))
        .build()
        .unwrap();
    let ctx = ctx_with_hooks(vec![Arc::new(CancelAfterStops::new(&["a2", "b"]))]);

    let events = collect_within_5s(&graph, ctx).await;

    assert_rounds_contiguous(&owner_seq_with_updates(&events));
    let got = labels(&events);
    let call = got.iter().position(|l| l == "call:a1_2").unwrap();
    assert_eq!(
        got.get(call + 1..call + 3).unwrap_or_default(),
        ["cancelled:a1_1", "cancelled:a1_2"],
        "{got:?}"
    );
    assert_per_branch_order(&events, "a2", &["msg:a2:a2 head", "call:a2_1", "res:a2_1"]);
    assert_per_branch_order(&events, "b", &["msg:b:b head", "call:b_1", "res:b_1"]);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_prefired_token_starts_no_node() {
    let token = CancellationToken::new();
    token.cancel();
    let (a, a_runs) = counting("a");
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", a)
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(()).with_cancel(token)).await;

    assert!(
        matches!(events.as_slice(), [AgentEvent::RunStarted { .. }]),
        "{events:#?}"
    );
    assert_did_not_run(&a_runs);
}

/// A node can have no wake yet when the graph sees the cancel. The drain must
/// still poll it.
#[tokio::test]
async fn graph_drain_polls_a_node_that_has_no_wake() {
    let parked = Arc::new(Notify::new());
    let graph = GraphAgent::builder()
        .name("g")
        .node(
            "n",
            ParkedAgent {
                parked: parked.clone(),
            },
        )
        .node("c", CancelWhenParked { parked })
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_eq!(
        labels(&events),
        ["msg:n:late"],
        "the finished message of the parked node is in the stream"
    );
    assert_no_terminal(&events);
}

// --- SMA-1135: each event names its node ---

#[tokio::test]
async fn each_graph_event_has_the_path_of_its_node() {
    let nodes = ["a", "b", "c", "d"];
    let mut builder = GraphAgent::builder().name("diamond");
    for name in nodes {
        builder = builder.node(name, agent_with_a_tool_round(name));
    }
    let graph = builder
        .edge("a", "b")
        .edge("a", "c")
        .edge("b", "d")
        .edge("c", "d")
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    for name in nodes {
        // The node has all its events: deltas, `ModelUsage` and items.
        assert_eq!(
            at_path(&events, name),
            as_a_branch(&agent_with_a_tool_round(name)).await,
            "the events with the path {name}"
        );
    }
    let own: Vec<_> = with_paths(&events)
        .into_iter()
        .filter(|(path, _)| path.is_empty())
        .map(|(_, ev)| ev)
        .collect();
    let [AgentEvent::RunStarted { .. }, answer, AgentEvent::RunCompleted { .. }] = own.as_slice()
    else {
        panic!("not only the events of the graph itself: {own:#?}");
    };
    assert_eq!(label(answer).as_deref(), Some("msg:diamond:d oned two"));
}

/// `x` gives its text after `open`, and `y` gives its text after `x`. Then `y`
/// sends `gate`. So `closing_a` holds the outer floor, and the events of both
/// wait in one queue of the outer agent.
fn x_then_y(outer: &str, open: &Arc<Notify>, gate: &Arc<Notify>) -> [Script; 2] {
    let next = Arc::new(Notify::new());
    let text = |key: &str| msg_and_complete(key, &format!("{outer}/{key} done"), 0);
    [
        Script::new(
            "x",
            vec![
                Step::Wait(open.clone()),
                Step::Emit(text("x")),
                Step::Signal(next.clone()),
            ],
        ),
        Script::new(
            "y",
            vec![
                Step::Wait(next),
                Step::Emit(text("y")),
                Step::Signal(gate.clone()),
            ],
        ),
    ]
}

/// The messages with their paths, without the answer of the outer agent.
fn messages_with_paths(events: &[AgentEvent]) -> Vec<(String, String)> {
    let mut all: Vec<_> = with_paths(events)
        .into_iter()
        .filter_map(|(path, ev)| Some((path, label(&ev).filter(|l| l.starts_with("msg:"))?)))
        .collect();
    let (path, _) = all.pop().expect("the answer of the outer agent");
    assert_eq!(path, "");
    all
}

#[tokio::test]
async fn a_parallel_agent_in_a_node_gives_nested_paths() {
    let (open, gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let [x, y] = x_then_y("n", &open, &gate);
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", closing_a(&open, &gate))
        .node("n", ParallelAgent::new("inner", "").add(x).add(y))
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_eq!(
        messages_with_paths(&events),
        [
            ("a", "msg:a:a head"),
            ("n/x", "msg:x:n/x done"),
            ("n/y", "msg:y:n/y done"),
            ("n", r#"msg:inner:{"x":"n/x done","y":"n/y done"}"#),
        ]
        .map(|(path, label)| (path.to_owned(), label.to_owned()))
    );
}

#[tokio::test]
async fn a_graph_in_a_branch_gives_nested_paths() {
    let (open, gate) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let [x, y] = x_then_y("n", &open, &gate);
    let inner = GraphAgent::builder()
        .name("inner")
        .node("x", x)
        .node("y", y)
        .edge("x", "y")
        .build()
        .unwrap();
    let par = ParallelAgent::new("par", "")
        .add(closing_a(&open, &gate))
        .branch("n", inner);

    let events = collect_within_5s(&par, RunContext::ephemeral(())).await;

    assert_eq!(
        messages_with_paths(&events),
        [
            ("a", "msg:a:a head"),
            ("n/x", "msg:x:n/x done"),
            ("n/y", "msg:y:n/y done"),
            ("n", "msg:inner:n/y done"),
        ]
        .map(|(path, label)| (path.to_owned(), label.to_owned()))
    );
}

#[tokio::test]
async fn a_failed_node_ends_with_the_empty_path() {
    let bad = MockAgent::new("bad", |_| {
        vec![
            assistant_msg("bad", "bad text"),
            AgentEvent::RunFailed {
                error: "nope".to_owned(),
            },
        ]
    });
    let graph = GraphAgent::builder()
        .name("g")
        .node("bad", bad)
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    let all = with_paths(&events);
    let [.., (text_path, text), (end_path, end)] = all.as_slice() else {
        panic!("too few events: {all:#?}");
    };
    assert_eq!(label(text).as_deref(), Some("msg:bad:bad text"));
    assert!(matches!(end, AgentEvent::RunFailed { .. }), "{end:?}");
    assert_eq!((text_path.as_str(), end_path.as_str()), ("bad", ""));
}

#[tokio::test]
async fn graph_no_delta_after_a_cancel_on_a_marker() {
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", twenty_deltas("a"))
        .node("b", twenty_deltas("b"))
        .build()
        .unwrap();

    assert_no_delta_after_a_cancel_on_a_marker(&graph).await;
}

#[tokio::test]
async fn graph_round_that_a_cancel_closes_keeps_its_nested_path() {
    let [s, o] = two_cut_rounds();
    let inner = GraphAgent::builder()
        .name("inner")
        .node("a", o)
        .build()
        .unwrap();
    let graph = GraphAgent::builder()
        .name("g")
        .node("o", inner)
        .node("s", s)
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_cut_rounds_have_their_paths(&events);
    assert_no_terminal(&events);
}

#[tokio::test]
async fn graph_call_that_a_failed_child_left_open_closes_at_its_path() {
    let graph = GraphAgent::builder()
        .name("g")
        .node("a", merge_with_a_failed_child())
        .build()
        .unwrap();

    let events = collect_within_5s(&graph, RunContext::ephemeral(())).await;

    assert_the_open_call_closes_at_its_path(&events);
    assert!(matches!(events.last(), Some(AgentEvent::RunFailed { .. })));
}
