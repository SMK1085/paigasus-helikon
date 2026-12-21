//! SMA-325 — ParallelAgent: concurrent branches, disjoint state keys,
//! deterministic final_output, collect-all failure.

#[path = "common/mod.rs"]
mod common;

use common::{msg_and_complete, MockAgent};
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    project, Agent, AgentError, AgentEvent, AgentInput, ContentPart, Item, ParallelAgent,
    RunContext, RunError, RunResultStreaming, SessionRecorder,
};
use serde_json::json;

fn ctx() -> RunContext<()> {
    RunContext::ephemeral(())
}

#[tokio::test]
async fn writes_disjoint_keys_sums_usage_deterministic_output() {
    let pa = ParallelAgent::new("fetch", "fetch A and B")
        .add(MockAgent::new("fetchA", |_| {
            msg_and_complete("fetchA", "data-A", 3)
        }))
        .add(MockAgent::new("fetchB", |_| {
            msg_and_complete("fetchB", "data-B", 4)
        }));

    let ctx = ctx();
    let state = ctx.state().clone();
    let result =
        RunResultStreaming::new(pa.run(ctx, AgentInput::from_user_text("go")).await.unwrap())
            .collect()
            .await
            .unwrap();

    assert_eq!(state.get("fetchA"), Some(json!("data-A")));
    assert_eq!(state.get("fetchB"), Some(json!("data-B")));
    assert_eq!(result.usage.total_tokens, 7, "summed across branches");
    assert_eq!(
        result.final_output, r#"{"fetchA":"data-A","fetchB":"data-B"}"#,
        "deterministic sorted-key JSON"
    );
}

#[tokio::test]
async fn one_branch_fails_emits_single_aggregate_run_failed() {
    let ok = MockAgent::new("ok", |_| msg_and_complete("ok", "fine", 0));
    let bad = MockAgent::new("bad", |ctx| {
        ctx.failure_handle()
            .set(AgentError::Other(anyhow::anyhow!("nope")));
        vec![
            AgentEvent::RunStarted {
                agent: "bad".to_owned(),
            },
            AgentEvent::RunFailed {
                error: "nope".to_owned(),
            },
        ]
    });
    let pa = ParallelAgent::new("p", "").add(ok).add(bad);

    // Drain manually to assert exactly one aggregate RunFailed (child's swallowed).
    let mut stream = pa
        .run(ctx(), AgentInput::from_user_text("go"))
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Some(e) = stream.next().await {
        events.push(e);
    }
    let fails = events
        .iter()
        .filter(|e| matches!(e, AgentEvent::RunFailed { .. }))
        .count();
    assert_eq!(
        fails, 1,
        "one aggregate RunFailed; child RunFailed swallowed"
    );

    // And the structured error reaches collect via the failure slot.
    let ctx = ctx();
    let failure = ctx.failure_handle();
    let pa2 = ParallelAgent::new("p", "")
        .add(MockAgent::new("ok", |_| msg_and_complete("ok", "fine", 0)))
        .add(MockAgent::new("bad", |ctx| {
            ctx.failure_handle()
                .set(AgentError::Other(anyhow::anyhow!("nope")));
            vec![
                AgentEvent::RunStarted {
                    agent: "bad".to_owned(),
                },
                AgentEvent::RunFailed {
                    error: "nope".to_owned(),
                },
            ]
        }));
    let err = RunResultStreaming::with_failure(
        pa2.run(ctx, AgentInput::from_user_text("go"))
            .await
            .unwrap(),
        failure,
    )
    .collect()
    .await
    .expect_err("aggregate failure");
    assert!(
        matches!(err, RunError::Agent(AgentError::Other(_))),
        "got {err:?}"
    );
}

#[tokio::test]
async fn duplicate_branch_keys_fail_fast() {
    // Two branches keyed "dup" would write the same state key by completion order
    // (nondeterministic) — the agent must reject this before starting any branch.
    let pa = ParallelAgent::new("p", "")
        .branch(
            "dup",
            MockAgent::new("a", |_| msg_and_complete("a", "A", 0)),
        )
        .branch(
            "dup",
            MockAgent::new("b", |_| msg_and_complete("b", "B", 0)),
        );

    let ctx = ctx();
    let failure = ctx.failure_handle();
    let err = RunResultStreaming::with_failure(
        pa.run(ctx, AgentInput::from_user_text("go")).await.unwrap(),
        failure,
    )
    .collect()
    .await
    .expect_err("duplicate branch keys rejected");
    assert!(
        matches!(err, RunError::Agent(AgentError::Other(_))),
        "got {err:?}"
    );
}

#[tokio::test]
async fn parallel_agent_rejects_resolutions() {
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r = runs.clone();
    let child = MockAgent::new("child", move |_| {
        r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        msg_and_complete("child", "ran", 0)
    });
    let par = ParallelAgent::new("par", "").branch("k", child);
    let input = AgentInput::from_user_text("x")
        .with_resolution("d1", paigasus_helikon_core::ToolResolution::Approved);
    let events: Vec<AgentEvent> = par.run(ctx(), input).await.unwrap().collect().await;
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
async fn cancelled_branch_ends_parallel_with_no_terminal() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let t = token.clone();
    let par = ParallelAgent::new("par", "")
        .branch("a", MockAgent::new("a", |_| msg_and_complete("a", "A", 0)))
        .branch(
            "b",
            MockAgent::new("b", move |_| {
                t.cancel();
                vec![common::assistant_msg("b", "partial")]
            }),
        );
    let events: Vec<AgentEvent> = par
        .run(
            RunContext::ephemeral(()).with_cancel(token),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap()
        .collect()
        .await;
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event"
    );
}

#[tokio::test]
async fn cancel_in_branch_start_starts_no_next_branch() {
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r = runs.clone();
    let par = ParallelAgent::new("par", "")
        .branch(
            "a",
            MockAgent::new("a", |ctx| {
                ctx.cancel().cancel();
                msg_and_complete("a", "A", 0)
            }),
        )
        .branch(
            "b",
            MockAgent::new("b", move |_| {
                r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                msg_and_complete("b", "B", 0)
            }),
        );
    let events: Vec<AgentEvent> = par
        .run(ctx(), AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await;
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(common::agent_updated_names(&events), ["a"]);
    assert!(!events.iter().any(AgentEvent::is_terminal));
}

#[tokio::test]
async fn consumer_cancel_on_agent_updated_starts_no_branch() {
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r = runs.clone();
    let par = ParallelAgent::new("par", "").branch(
        "a",
        MockAgent::new("a", move |_| {
            r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            msg_and_complete("a", "A", 0)
        }),
    );
    let token = paigasus_helikon_core::CancellationToken::new();
    let stream = par
        .run(
            RunContext::ephemeral(()).with_cancel(token.clone()),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap();
    let events = common::collect_cancel_on_agent_updated(stream, &token).await;
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(!events.iter().any(AgentEvent::is_terminal));
}

#[tokio::test]
async fn duplicate_key_with_prefired_token_still_fails() {
    let token = paigasus_helikon_core::CancellationToken::new();
    token.cancel();
    let par = ParallelAgent::new("par", "")
        .branch(
            "dup",
            MockAgent::new("a", |_| msg_and_complete("a", "A", 0)),
        )
        .branch(
            "dup",
            MockAgent::new("b", |_| msg_and_complete("b", "B", 0)),
        );
    let events: Vec<AgentEvent> = par
        .run(
            RunContext::ephemeral(()).with_cancel(token),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap()
        .collect()
        .await;
    assert!(matches!(
        events.last(),
        Some(AgentEvent::RunFailed { error }) if error == "duplicate parallel branch key: dup"
    ));
    assert!(common::agent_updated_names(&events).is_empty());
}

// --- SMA-979: the tool round of each branch stays together ---

/// The text of a synthetic cancel result (core's `CANCELLED_TOOL_CALL_TEXT`).
const CANCELLED_TOOL_CALL_TEXT: &str = "tool call did not complete (run cancelled/timed out)";

/// The kind of one semantic item, for the round checks.
#[derive(Debug, Clone, PartialEq)]
enum Kind {
    Msg,
    Call(String),
    Result(String),
}

/// The owner of a call id: the part before the first `_`.
fn call_owner(call_id: &str) -> String {
    call_id.split('_').next().unwrap_or(call_id).to_owned()
}

/// The owner and kind of each message, call and result, in order. Other
/// events are skipped.
fn owner_seq_events(events: &[AgentEvent]) -> Vec<(String, Kind)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::MessageOutput { item } => owner_kind(item),
            AgentEvent::ToolCallItem { item } => owner_kind(item),
            AgentEvent::ToolOutputItem { item } => owner_kind(item),
            _ => None,
        })
        .collect()
}

/// The owner and kind of each message, call and result of a projected log.
fn owner_seq_items(items: &[Item]) -> Vec<(String, Kind)> {
    items.iter().filter_map(owner_kind).collect()
}

fn owner_kind(item: &Item) -> Option<(String, Kind)> {
    match item {
        Item::AssistantMessage { agent, .. } => {
            Some((agent.clone().unwrap_or_else(|| "?".to_owned()), Kind::Msg))
        }
        Item::ToolCall { call_id, .. } => Some((call_owner(call_id), Kind::Call(call_id.clone()))),
        Item::ToolResult { call_id, .. } => {
            Some((call_owner(call_id), Kind::Result(call_id.clone())))
        }
        _ => None,
    }
}

/// G1: for each owner, no item of another owner comes inside a round of
/// that owner. A round starts at a message or a call of the owner (with no
/// open calls) and ends at the result that answers its last open call. A
/// round that starts at a message with no call after it is the message only.
fn assert_rounds_contiguous(seq: &[(String, Kind)]) {
    let mut owners: Vec<&String> = seq.iter().map(|(o, _)| o).collect();
    owners.sort();
    owners.dedup();
    for owner in owners {
        let positions: Vec<usize> = seq
            .iter()
            .enumerate()
            .filter(|(_, (o, _))| o == owner)
            .map(|(p, _)| p)
            .collect();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        let mut open: Vec<String> = Vec::new();
        let mut start: Option<usize> = None;
        for (k, &p) in positions.iter().enumerate() {
            let kind = &seq[p].1;
            match (start, kind) {
                (None, Kind::Msg) => {
                    let next_is_call = positions
                        .get(k + 1)
                        .is_some_and(|&q| matches!(seq[q].1, Kind::Call(_)));
                    if next_is_call {
                        start = Some(p);
                    } else {
                        spans.push((p, p));
                    }
                }
                (None, Kind::Call(id)) => {
                    start = Some(p);
                    open.push(id.clone());
                }
                (None, Kind::Result(_)) => {}
                (Some(_), Kind::Msg) => {}
                (Some(_), Kind::Call(id)) => open.push(id.clone()),
                (Some(s), Kind::Result(id)) => {
                    if let Some(at) = open.iter().position(|c| c == id) {
                        open.remove(at);
                    }
                    if open.is_empty() {
                        spans.push((s, p));
                        start = None;
                    }
                }
            }
        }
        if let (Some(s), Some(&last)) = (start, positions.last()) {
            spans.push((s, last));
        }
        for (s, e) in spans {
            assert!(
                seq[s..=e].iter().all(|(o, _)| o == owner),
                "a round of {owner} at {s}..={e} holds an item of another owner: {seq:#?}"
            );
        }
    }
}

/// A short label of a message, call or result.
fn label(ev: &AgentEvent) -> Option<String> {
    match ev {
        AgentEvent::MessageOutput {
            item: Item::AssistantMessage { agent, content },
        } => {
            let text: String = content
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            Some(format!("msg:{}:{text}", agent.as_deref().unwrap_or("?")))
        }
        AgentEvent::ToolCallItem {
            item: Item::ToolCall { call_id, .. },
        } => Some(format!("call:{call_id}")),
        AgentEvent::ToolOutputItem {
            item: Item::ToolResult { call_id, .. },
        } => Some(format!("res:{call_id}")),
        _ => None,
    }
}

/// G2/G3: the messages, calls and results of `owner` come out once each, in
/// the branch order.
fn assert_per_branch_order(events: &[AgentEvent], owner: &str, expected: &[&str]) {
    let got: Vec<String> = events
        .iter()
        .filter(|ev| {
            owner_seq_events(std::slice::from_ref(*ev))
                .first()
                .is_some_and(|(o, _)| o == owner)
        })
        .filter_map(label)
        .collect();
    assert_eq!(
        got, expected,
        "the order of branch {owner}; all: {events:#?}"
    );
}

fn call_ev(call_id: &str) -> AgentEvent {
    AgentEvent::ToolCallItem {
        item: Item::ToolCall {
            call_id: call_id.to_owned(),
            name: "t".to_owned(),
            args: json!({}),
        },
    }
}

fn result_ev(call_id: &str) -> AgentEvent {
    AgentEvent::ToolOutputItem {
        item: Item::ToolResult {
            call_id: call_id.to_owned(),
            content: vec![ContentPart::Text {
                text: format!("out {call_id}"),
            }],
        },
    }
}

/// A head message and a parallel batch of two calls, then the results.
fn long_round(owner: &str) -> Vec<AgentEvent> {
    vec![
        AgentEvent::RunStarted {
            agent: owner.to_owned(),
        },
        AgentEvent::ModelUsage {
            usage: common::usage_total(1),
        },
        common::assistant_msg(owner, &format!("{owner} head")),
        call_ev(&format!("{owner}_1")),
        call_ev(&format!("{owner}_2")),
        result_ev(&format!("{owner}_1")),
        result_ev(&format!("{owner}_2")),
        AgentEvent::RunCompleted {
            usage: common::usage_total(1),
        },
    ]
}

/// One round with a single call.
fn short_round(owner: &str) -> Vec<AgentEvent> {
    vec![
        AgentEvent::RunStarted {
            agent: owner.to_owned(),
        },
        AgentEvent::ModelUsage {
            usage: common::usage_total(1),
        },
        common::assistant_msg(owner, &format!("{owner} head")),
        call_ev(&format!("{owner}_1")),
        result_ev(&format!("{owner}_1")),
        AgentEvent::RunCompleted {
            usage: common::usage_total(1),
        },
    ]
}

/// Four messages `b1` to `b4` of `b`.
fn four_messages() -> Vec<AgentEvent> {
    let mut v = vec![AgentEvent::RunStarted {
        agent: "b".to_owned(),
    }];
    for t in ["b1", "b2", "b3", "b4"] {
        v.push(common::assistant_msg("b", t));
    }
    v.push(AgentEvent::RunCompleted {
        usage: common::usage_total(0),
    });
    v
}

async fn run_all(agent: &ParallelAgent<()>, ctx: RunContext<()>) -> Vec<AgentEvent> {
    agent
        .run(ctx, AgentInput::from_user_text("go"))
        .await
        .unwrap()
        .collect()
        .await
}

fn a_and_b() -> ParallelAgent<()> {
    ParallelAgent::new("par", "")
        .add(MockAgent::new("a", |_| long_round("a")))
        .add(MockAgent::new("b", |_| four_messages()))
}

fn projected_items(events: &[AgentEvent]) -> Vec<Item> {
    let mut recorder = SessionRecorder::new("par");
    for ev in events {
        recorder.observe(ev);
    }
    let stored = recorder.drain();
    project(&stored).messages
}

#[tokio::test]
async fn branch_round_is_not_split_by_a_sibling() {
    let events = run_all(&a_and_b(), ctx()).await;

    assert_rounds_contiguous(&owner_seq_events(&events));
    assert_per_branch_order(
        &events,
        "a",
        &["msg:a:a head", "call:a_1", "call:a_2", "res:a_1", "res:a_2"],
    );
    assert_per_branch_order(
        &events,
        "b",
        &["msg:b:b1", "msg:b:b2", "msg:b:b3", "msg:b:b4"],
    );
    let n = events.len();
    assert!(
        matches!(events[n - 1], AgentEvent::RunCompleted { .. }),
        "{events:#?}"
    );
    assert_eq!(
        label(&events[n - 2]).as_deref(),
        Some(r#"msg:par:{"a":"a head","b":"b4"}"#),
        "the aggregate JSON"
    );
}

#[tokio::test]
async fn recorded_log_keeps_each_round_together() {
    let events = run_all(&a_and_b(), ctx()).await;
    let items = projected_items(&events);

    assert_rounds_contiguous(&owner_seq_items(&items));
    let mut results = 0;
    for it in &items {
        if let Item::ToolResult { call_id, content } = it {
            results += 1;
            assert_eq!(
                content,
                &vec![ContentPart::Text {
                    text: format!("out {call_id}"),
                }],
                "each result is the text that the mock gave for {call_id}: {items:#?}"
            );
        }
    }
    assert_eq!(results, 2, "the two results of A: {items:#?}");
}

#[tokio::test]
async fn nested_parallel_keeps_every_round_together() {
    let inner = ParallelAgent::new("inner", "")
        .add(MockAgent::new("a1", |_| short_round("a1")))
        .add(MockAgent::new("a2", |_| short_round("a2")));
    let outer = ParallelAgent::new("par", "")
        .add(inner)
        .add(MockAgent::new("b", |_| four_messages()));

    let events = run_all(&outer, ctx()).await;
    assert_rounds_contiguous(&owner_seq_events(&events));
    assert_per_branch_order(&events, "a1", &["msg:a1:a1 head", "call:a1_1", "res:a1_1"]);
    assert_per_branch_order(&events, "a2", &["msg:a2:a2 head", "call:a2_1", "res:a2_1"]);
    assert_per_branch_order(
        &events,
        "b",
        &["msg:b:b1", "msg:b:b2", "msg:b:b3", "msg:b:b4"],
    );

    let items = projected_items(&events);
    assert_rounds_contiguous(&owner_seq_items(&items));
}

#[tokio::test]
async fn waiting_branch_state_is_set_before_its_events() {
    let pa = ParallelAgent::new("par", "")
        .add(MockAgent::new("a", |_| long_round("a")))
        .add(MockAgent::new("b", |_| msg_and_complete("b", "B", 0)));
    let ctx = ctx();
    let state = ctx.state().clone();
    let mut stream = pa.run(ctx, AgentInput::from_user_text("go")).await.unwrap();

    let mut seen_b = false;
    let mut checked = false;
    while let Some(ev) = stream.next().await {
        if let Some((owner, kind)) = owner_seq_events(std::slice::from_ref(&ev)).pop() {
            if owner == "b" {
                seen_b = true;
            }
            if owner == "a" && matches!(kind, Kind::Result(_)) && !checked {
                checked = true;
                assert_eq!(
                    state.get("b"),
                    Some(json!("B")),
                    "B's state is set on arrival"
                );
                assert!(!seen_b, "no B event comes inside A's round");
            }
        }
    }
    assert!(checked, "A's round has a result");
}

// --- SMA-979: a cancel flushes the queue of the floor ---

/// A branch that yields its events, then waits for ever with no terminal
/// event (as a branch that waits in a tool).
struct HangAfter {
    name: String,
    events: Vec<AgentEvent>,
}

impl HangAfter {
    fn new(name: &str, events: Vec<AgentEvent>) -> Self {
        Self {
            name: name.to_owned(),
            events,
        }
    }
}

#[async_trait::async_trait]
impl Agent<()> for HangAfter {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "yields its events, then hangs"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        Ok(Box::pin(
            futures_util::stream::iter(self.events.clone()).chain(futures_util::stream::pending()),
        ))
    }
}

/// A head message and two calls of `owner`, with no results.
fn open_round(owner: &str) -> Vec<AgentEvent> {
    vec![
        AgentEvent::RunStarted {
            agent: owner.to_owned(),
        },
        AgentEvent::ModelUsage {
            usage: common::usage_total(1),
        },
        common::assistant_msg(owner, &format!("{owner} head")),
        call_ev(&format!("{owner}_1")),
        call_ev(&format!("{owner}_2")),
    ]
}

/// The labels of the messages, calls and results, in order. A synthetic
/// cancel result has the label `cancelled:<call id>`.
fn labels(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::ToolOutputItem {
                item: Item::ToolResult { call_id, content },
            } if matches!(content.as_slice(), [ContentPart::Text { text }] if text == CANCELLED_TOOL_CALL_TEXT) => {
                Some(format!("cancelled:{call_id}"))
            }
            other => label(other),
        })
        .collect()
}

/// The flushed sequence of the cancel tests: A's open round, closed with
/// synthetic results, then B's message.
const FLUSHED: [&str; 6] = [
    "msg:a:a head",
    "call:a_1",
    "call:a_2",
    "cancelled:a_1",
    "cancelled:a_2",
    "msg:b:B",
];

/// Branch `a` hangs in an open round; branch `b` fires `token` when it starts
/// and completes.
fn hanging_a_cancelling_b(token: &paigasus_helikon_core::CancellationToken) -> ParallelAgent<()> {
    let t = token.clone();
    ParallelAgent::new("par", "")
        .add(HangAfter::new("a", open_round("a")))
        .add(MockAgent::new("b", move |_| {
            t.cancel();
            msg_and_complete("b", "B", 0)
        }))
}

async fn collect_within_5s(agent: &ParallelAgent<()>, ctx: RunContext<()>) -> Vec<AgentEvent> {
    tokio::time::timeout(std::time::Duration::from_secs(5), run_all(agent, ctx))
        .await
        .expect("the stream ends within 5 s")
}

#[tokio::test]
async fn cancel_flushes_the_queue_without_a_runner() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let par = hanging_a_cancelling_b(&token);
    let events = collect_within_5s(&par, RunContext::ephemeral(()).with_cancel(token)).await;

    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event: {events:#?}"
    );
    assert_eq!(labels(&events), FLUSHED, "{events:#?}");
}

#[tokio::test]
async fn cancel_after_every_branch_ended_still_completes() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let t = token.clone();
    let par = ParallelAgent::new("par", "")
        .add(MockAgent::new("a", |_| msg_and_complete("a", "A", 0)))
        .add(MockAgent::new("b", move |_| {
            t.cancel();
            msg_and_complete("b", "B", 0)
        }));
    let events = collect_within_5s(&par, RunContext::ephemeral(()).with_cancel(token)).await;

    let n = events.len();
    assert!(n >= 2, "{events:#?}");
    assert_eq!(
        label(&events[n - 2]).as_deref(),
        Some(r#"msg:par:{"a":"A","b":"B"}"#),
        "the aggregate output: {events:#?}"
    );
    assert!(
        matches!(events[n - 1], AgentEvent::RunCompleted { .. }),
        "{events:#?}"
    );
}

/// A hook that never returns on `OnSubagentStop`.
struct PendingStopHook;

#[async_trait::async_trait]
impl paigasus_helikon_core::Hook<()> for PendingStopHook {
    async fn on_event(
        &self,
        _ctx: &RunContext<()>,
        event: &paigasus_helikon_core::HookEvent,
    ) -> paigasus_helikon_core::HookDecision {
        if matches!(
            event,
            paigasus_helikon_core::HookEvent::OnSubagentStop { .. }
        ) {
            std::future::pending::<()>().await;
        }
        paigasus_helikon_core::HookDecision::Allow
    }
}

#[tokio::test]
async fn slow_subagent_stop_hook_does_not_block_the_flush() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let par = hanging_a_cancelling_b(&token);
    let mut hooks = paigasus_helikon_core::HookRegistry::<()>::new();
    hooks.push(std::sync::Arc::new(PendingStopHook));
    let after = StopCounter::default();
    hooks.push(std::sync::Arc::new(after.clone()));
    let ctx = RunContext::ephemeral(())
        .with_cancel(token)
        .with_hooks(hooks);
    // The cancel drops the call of the hook that waits; the agent does not
    // call that hook again, so the stream ends after the flush.
    let events = collect_within_5s(&par, ctx).await;

    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "no terminal event: {events:#?}"
    );
    assert_eq!(labels(&events), FLUSHED, "{events:#?}");
    assert_eq!(
        after.stops(),
        ["b"],
        "the hook after the interrupted one fires once, after the flush"
    );
}

/// A hook that records the agent of each `OnSubagentStop`.
#[derive(Clone, Default)]
struct StopCounter(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl StopCounter {
    fn stops(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl paigasus_helikon_core::Hook<()> for StopCounter {
    async fn on_event(
        &self,
        _ctx: &RunContext<()>,
        event: &paigasus_helikon_core::HookEvent,
    ) -> paigasus_helikon_core::HookDecision {
        if let paigasus_helikon_core::HookEvent::OnSubagentStop { agent } = event {
            self.0.lock().unwrap().push(agent.clone());
        }
        paigasus_helikon_core::HookDecision::Allow
    }
}

/// A stream that wakes itself and returns `Pending` the given number of times,
/// then ends. `select_all` polls a self-woken branch again in the same poll
/// while another branch is in the set, so one self-wake can stay hidden. With
/// two or more, `select_all` itself returns a self-woken `Pending`.
struct SelfWakeTimes(u8);

impl futures_util::Stream for SelfWakeTimes {
    type Item = AgentEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<AgentEvent>> {
        if self.0 == 0 {
            std::task::Poll::Ready(None)
        } else {
            self.0 -= 1;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

/// A branch that fires the token when it starts, yields its head, returns
/// self-woken `Pending`s, then yields its tail.
struct CancelThenPauseOnce {
    name: String,
    token: paigasus_helikon_core::CancellationToken,
}

#[async_trait::async_trait]
impl Agent<()> for CancelThenPauseOnce {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        "fires the token, then pauses with self-wakes"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        self.token.cancel();
        let mut events = msg_and_complete(&self.name, "B", 0);
        let tail = events.split_off(events.len() - 1);
        Ok(Box::pin(
            futures_util::stream::iter(events)
                .chain(SelfWakeTimes(3))
                .chain(futures_util::stream::iter(tail)),
        ))
    }
}

#[tokio::test]
async fn cancel_drain_that_reaches_the_end_completes() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let par = ParallelAgent::new("par", "")
        .add(MockAgent::new("a", |_| msg_and_complete("a", "A", 0)))
        .add(CancelThenPauseOnce {
            name: "b".to_owned(),
            token: token.clone(),
        });
    let counter = StopCounter::default();
    let mut hooks = paigasus_helikon_core::HookRegistry::<()>::new();
    hooks.push(std::sync::Arc::new(counter.clone()));
    let ctx = RunContext::ephemeral(())
        .with_cancel(token)
        .with_hooks(hooks);
    // The cancel wins the race at the pause of `b`; the drain then takes the
    // rest of `b` and reaches the end of the merge.
    let events = collect_within_5s(&par, ctx).await;

    let n = events.len();
    assert!(n >= 2, "{events:#?}");
    assert_eq!(
        label(&events[n - 2]).as_deref(),
        Some(r#"msg:par:{"a":"A","b":"B"}"#),
        "the aggregate output: {events:#?}"
    );
    assert!(
        matches!(events[n - 1], AgentEvent::RunCompleted { .. }),
        "{events:#?}"
    );
    let mut stops = counter.stops();
    stops.sort();
    assert_eq!(stops, ["a", "b"], "each branch's stop hook fires once");
}

/// A hook that cancels the run on `OnSubagentStop` of `b`.
struct CancelOnStopOfB;

#[async_trait::async_trait]
impl paigasus_helikon_core::Hook<()> for CancelOnStopOfB {
    async fn on_event(
        &self,
        ctx: &RunContext<()>,
        event: &paigasus_helikon_core::HookEvent,
    ) -> paigasus_helikon_core::HookDecision {
        if matches!(event, paigasus_helikon_core::HookEvent::OnSubagentStop { agent } if agent == "b")
        {
            ctx.cancel().cancel();
        }
        paigasus_helikon_core::HookDecision::Allow
    }
}

#[tokio::test]
async fn hook_that_cancels_flushes_the_queue() {
    let par = ParallelAgent::new("par", "")
        .add(HangAfter::new("a", open_round("a")))
        .add(MockAgent::new("b", |_| msg_and_complete("b", "B", 0)));
    let mut hooks = paigasus_helikon_core::HookRegistry::<()>::new();
    hooks.push(std::sync::Arc::new(CancelOnStopOfB));
    let events = collect_within_5s(&par, RunContext::ephemeral(()).with_hooks(hooks)).await;

    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event: {events:#?}"
    );
    assert_eq!(labels(&events), FLUSHED, "{events:#?}");
}

// --- SMA-979: a branch that is always ready does not starve the consumer ---

/// The most items that `AlwaysReady` gives. The bound lets the code before
/// the fix end the test with a failed assertion, not a hang.
const READY_ITEMS: usize = 200_000;

/// The merge loop yields to the consumer after this many events in a row
/// that give no output (the private const of the merge loop).
const QUIET_BOUND: usize = 64;

/// The most items that the cancel drain takes (the private const of the
/// merge loop).
const DRAIN_BOUND: usize = 4096;

/// A branch stream that is always ready: `RunStarted`, then token deltas, up
/// to `READY_ITEMS` items. It counts the items it gave. At item `cancel_at`
/// it fires the token. With `pause`, it then returns self-woken `Pending`
/// three times, so that the merge loop sees the cancel at once.
struct ReadyStream {
    given: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    cancel_at: Option<(usize, paigasus_helikon_core::CancellationToken)>,
    pause: bool,
    pauses: u8,
}

impl futures_util::Stream for ReadyStream {
    type Item = AgentEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<AgentEvent>> {
        if self.pauses > 0 {
            self.pauses -= 1;
            cx.waker().wake_by_ref();
            return std::task::Poll::Pending;
        }
        let n = self.given.load(std::sync::atomic::Ordering::SeqCst);
        if n >= READY_ITEMS {
            return std::task::Poll::Ready(None);
        }
        let ev = if n == 0 {
            AgentEvent::RunStarted {
                agent: "b".to_owned(),
            }
        } else {
            AgentEvent::TokenDelta {
                text: "x".to_owned(),
            }
        };
        self.given.store(n + 1, std::sync::atomic::Ordering::SeqCst);
        let fire = matches!(&self.cancel_at, Some((at, _)) if *at == n + 1);
        if fire {
            if let Some((_, token)) = &self.cancel_at {
                token.cancel();
            }
            if self.pause {
                self.pauses = 3;
            }
        }
        std::task::Poll::Ready(Some(ev))
    }
}

/// A branch agent with a `ReadyStream`.
struct AlwaysReady {
    given: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    cancel_at: Option<(usize, paigasus_helikon_core::CancellationToken)>,
    pause: bool,
}

impl AlwaysReady {
    fn new(given: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
        Self {
            given: given.clone(),
            cancel_at: None,
            pause: false,
        }
    }

    fn cancel_at(mut self, at: usize, token: &paigasus_helikon_core::CancellationToken) -> Self {
        self.cancel_at = Some((at, token.clone()));
        self
    }

    fn pause_after_cancel(mut self) -> Self {
        self.pause = true;
        self
    }
}

#[async_trait::async_trait]
impl Agent<()> for AlwaysReady {
    fn name(&self) -> &str {
        "b"
    }
    fn description(&self) -> &str {
        "always ready"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        Ok(Box::pin(ReadyStream {
            given: self.given.clone(),
            cancel_at: self.cancel_at.clone(),
            pause: self.pause,
            pauses: 0,
        }))
    }
}

/// The labels of the cancel tests with an always-ready `b`: A's open round,
/// closed with synthetic results. The token deltas of `b` have no label.
const A_FLUSHED: [&str; 5] = [
    "msg:a:a head",
    "call:a_1",
    "call:a_2",
    "cancelled:a_1",
    "cancelled:a_2",
];

#[tokio::test]
async fn one_poll_returns_after_a_bounded_run_of_queued_events() {
    let given = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let par = ParallelAgent::new("par", "")
        .add(HangAfter::new("a", open_round("a")))
        .add(AlwaysReady::new(&given));
    let mut stream = par
        .run(ctx(), AgentInput::from_user_text("go"))
        .await
        .unwrap();

    // Poll by hand: each poll must give control back after a bounded number
    // of queued events of `b`. Before the fix, one poll ran until `b` ended.
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut events = Vec::new();
    let mut max_step = 0;
    let mut pendings = 0;
    for _ in 0..1000 {
        let before = given.load(std::sync::atomic::Ordering::SeqCst);
        let polled = stream.poll_next_unpin(&mut cx);
        let step = given.load(std::sync::atomic::Ordering::SeqCst) - before;
        max_step = max_step.max(step);
        match polled {
            std::task::Poll::Ready(Some(ev)) => events.push(ev),
            std::task::Poll::Ready(None) => break,
            std::task::Poll::Pending => pendings += 1,
        }
    }

    assert!(
        max_step <= 2 * QUIET_BOUND,
        "one poll took {max_step} events of b"
    );
    assert!(pendings > 0, "the stream gave control back with Pending");
    assert_eq!(
        labels(&events),
        ["msg:a:a head", "call:a_1", "call:a_2"],
        "A holds the floor; the deltas of b wait"
    );
}

#[tokio::test]
async fn always_ready_branch_does_not_hide_a_cancel() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let given = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let par = ParallelAgent::new("par", "")
        .add(HangAfter::new("a", open_round("a")))
        .add(AlwaysReady::new(&given).cancel_at(100, &token));
    let events = collect_within_5s(&par, RunContext::ephemeral(()).with_cancel(token)).await;

    let n = given.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        n <= 100 + QUIET_BOUND + DRAIN_BOUND + 16,
        "the agent saw the cancel only after {n} events of b"
    );
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event"
    );
    assert_eq!(labels(&events), A_FLUSHED);
}

#[tokio::test]
async fn cancel_drain_of_an_always_ready_branch_is_bounded() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let given = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let par = ParallelAgent::new("par", "")
        .add(HangAfter::new("a", open_round("a")))
        .add(
            AlwaysReady::new(&given)
                .cancel_at(100, &token)
                .pause_after_cancel(),
        );
    // The pause lets the merge loop see the cancel at once. The drain then
    // meets a branch that is ready for ever and must stop at its bound.
    let events = collect_within_5s(&par, RunContext::ephemeral(()).with_cancel(token)).await;

    let n = given.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        n <= 100 + DRAIN_BOUND + 16,
        "the cancel drain took {n} events of b"
    );
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event"
    );
    assert_eq!(labels(&events), A_FLUSHED);
}
