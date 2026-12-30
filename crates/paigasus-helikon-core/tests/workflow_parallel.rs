//! SMA-325 — ParallelAgent: concurrent branches, disjoint state keys,
//! deterministic final_output, collect-all failure.

#[path = "common/mod.rs"]
mod common;

use common::{
    assert_no_delta_and_the_round_of_b, assert_per_branch_order, assert_rounds_contiguous,
    assistant_msg, closing_a, collect_within_5s, four_messages, hanging, is_delta, label, label_at,
    labels, long_round, msg_and_complete, open_round, owner_seq_events, owner_seq_items,
    projected_items, result_ev, run_all, short_round, token_delta, usage_total, AlwaysReady,
    CancelThenPauseOnce, CancelWhenParked, HangAfter, Kind, MockAgent, ParkedAgent,
    PendingStopHook, Script, Step, StopCounter, DRAIN_BOUND, QUIET_BOUND,
};
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, ContentPart, Item, ParallelAgent, RunContext,
    RunError, RunResultStreaming,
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

#[test]
#[should_panic(expected = "holds an item of another owner")]
fn round_check_sees_an_update_inside_a_round() {
    let ev = AgentEvent::AgentUpdated {
        agent: "s".to_owned(),
    };
    let seq =
        common::owner_seq_with_updates(&[common::call_ev("a_1"), ev, common::result_ev("a_1")]);
    common::assert_rounds_contiguous(&seq);
}

#[test]
fn round_check_accepts_an_update_before_a_round() {
    let ev = AgentEvent::AgentUpdated {
        agent: "a".to_owned(),
    };
    let seq =
        common::owner_seq_with_updates(&[ev, common::call_ev("a_1"), common::result_ev("a_1")]);
    common::assert_rounds_contiguous(&seq);
}

// The update of `a` is between the head message and the call. The head message
// must still open the round, so the message of `b` is inside it.
#[test]
#[should_panic(expected = "holds an item of another owner")]
fn round_check_ignores_an_own_update_after_the_head_message() {
    let ev = AgentEvent::AgentUpdated {
        agent: "a".to_owned(),
    };
    let seq = common::owner_seq_with_updates(&[
        common::assistant_msg("a", "a head"),
        ev,
        common::assistant_msg("b", "b1"),
        common::call_ev("a_1"),
        common::result_ev("a_1"),
    ]);
    common::assert_rounds_contiguous(&seq);
}

fn a_and_b() -> ParallelAgent<()> {
    ParallelAgent::new("par", "")
        .add(MockAgent::new("a", |_| long_round("a")))
        .add(MockAgent::new("b", |_| four_messages()))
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
    let items = projected_items("par", &events);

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

    let items = projected_items("par", &events);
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

/// A branch can have no wake yet when the agent sees the cancel. The drain must
/// still poll it.
#[tokio::test]
async fn cancel_drain_polls_a_branch_that_has_no_wake() {
    let parked = std::sync::Arc::new(tokio::sync::Notify::new());
    let par = ParallelAgent::new("par", "")
        .add(ParkedAgent {
            parked: parked.clone(),
        })
        .add(CancelWhenParked { parked });

    let events = collect_within_5s(&par, ctx()).await;

    assert_eq!(
        labels(&events),
        ["msg:n:late"],
        "the finished message of the parked branch is in the stream: {events:#?}"
    );
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event: {events:#?}"
    );
}

// --- SMA-1017: no delta comes out after a cancel ---

fn assert_no_terminal(events: &[AgentEvent]) {
    assert!(
        !events.iter().any(AgentEvent::is_terminal),
        "a cancelled run ends with no terminal event; the last event: {:?}",
        events.last()
    );
}

fn assert_ends_with_completed(events: &[AgentEvent]) {
    assert!(
        matches!(events.last(), Some(AgentEvent::RunCompleted { .. })),
        "the last event must be RunCompleted, got {:?}",
        events.last()
    );
}

/// `a` hangs in an open round. `b` queues `n` token deltas, one delta of each
/// other type and a finished round, then the token fires.
async fn check_flush_of_a_queue_with_deltas(n: usize) {
    let open = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut b_events = vec![token_delta(); n];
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
    let par = ParallelAgent::new("par", "")
        .branch("a", hanging("a", &[&open]))
        .branch(
            "b",
            Script::new(
                "b",
                vec![Step::Wait(open.clone()), Step::Emit(b_events), Step::Cancel],
            ),
        );

    let events = collect_within_5s(&par, ctx()).await;

    let deltas = events.iter().filter(|e| is_delta(e)).count();
    assert_eq!(deltas, 0, "the flush holds no delta (n = {n})");
    let mut want = A_FLUSHED.to_vec();
    want.extend(["msg:b:b head", "call:b_1", "res:b_1"]);
    assert_eq!(labels(&events), want, "n = {n}");
    assert_no_terminal(&events);
}

#[tokio::test]
async fn flush_of_a_small_queue_drops_the_deltas_and_keeps_the_round() {
    check_flush_of_a_queue_with_deltas(50).await;
}

// The queue has more events than a runner takes after a cancel.
#[tokio::test]
async fn flush_of_a_large_queue_drops_the_deltas_and_keeps_the_round() {
    check_flush_of_a_queue_with_deltas(5000).await;
}

/// `b` queues more deltas than a runner takes after a cancel, then a finished
/// round, while `a` holds the floor. Then `a` does `rest`.
fn parallel_with_a_large_queue(rest: Vec<Step>) -> ParallelAgent<()> {
    let open = std::sync::Arc::new(tokio::sync::Notify::new());
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut a_steps = vec![
        Step::Emit(open_round("a")),
        Step::Signal(open.clone()),
        Step::Wait(gate.clone()),
    ];
    a_steps.extend(rest);
    let mut b_events = vec![token_delta(); DRAIN_BOUND + 1000];
    b_events.extend(short_round("b").into_iter().skip(1));
    ParallelAgent::new("par", "")
        .branch("a", Script::new("a", a_steps))
        .branch(
            "b",
            Script::new(
                "b",
                vec![Step::Wait(open), Step::Emit(b_events), Step::Signal(gate)],
            ),
        )
}

#[tokio::test]
async fn cancel_during_a_large_yield_drops_the_other_deltas() {
    let par = parallel_with_a_large_queue(vec![Step::Emit(vec![
        result_ev("a_1"),
        result_ev("a_2"),
        AgentEvent::RunCompleted {
            usage: usage_total(1),
        },
    ])]);
    let token = paigasus_helikon_core::CancellationToken::new();
    let mut stream = par
        .run(
            ctx().with_cancel(token.clone()),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap();

    // `res:a_2` releases the queue of `b`. The token fires while the agent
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
    assert_ends_with_completed(&events);
}

// The token fires in the same poll that gives the last result of `a`. The
// merge loop polls the branches first, so it takes the result before it sees the
// cancel, and the result releases the queue of `b`.
#[tokio::test]
async fn cancel_in_the_poll_of_the_last_result_drops_the_deltas() {
    let par = parallel_with_a_large_queue(vec![
        Step::Emit(vec![result_ev("a_1")]),
        Step::Cancel,
        Step::Emit(vec![result_ev("a_2")]),
        Step::Hang,
    ]);

    let events = collect_within_5s(&par, ctx()).await;

    assert_no_delta_and_the_round_of_b(&events);
    assert_no_terminal(&events);
}

// The floor is free, so each delta of `b` reaches the yield of the merge loop.
// After the cancel the loop skips it. A skipped event must count as no output.
#[tokio::test]
async fn skipped_deltas_do_not_hide_a_cancel() {
    let token = paigasus_helikon_core::CancellationToken::new();
    let given = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let par =
        ParallelAgent::new("par", "").branch("b", AlwaysReady::new(&given).cancel_at(100, &token));

    let events = collect_within_5s(&par, ctx().with_cancel(token)).await;

    let n = given.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        n <= 100 + QUIET_BOUND + DRAIN_BOUND + 16,
        "the agent saw the cancel only after {n} events of b"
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
async fn queued_deltas_come_out_without_a_cancel() {
    let open = std::sync::Arc::new(tokio::sync::Notify::new());
    let gate = std::sync::Arc::new(tokio::sync::Notify::new());
    let mut b_events = vec![token_delta(); 200];
    b_events.push(assistant_msg("b", "b done"));
    b_events.push(AgentEvent::RunCompleted {
        usage: usage_total(0),
    });
    let par = ParallelAgent::new("par", "")
        .branch("a", closing_a(&open, &gate))
        // `b` gives all its events while `a` holds the floor.
        .branch(
            "b",
            Script::new(
                "b",
                vec![Step::Wait(open), Step::Emit(b_events), Step::Signal(gate)],
            ),
        );

    let events = collect_within_5s(&par, ctx()).await;

    let is_token = |e: &AgentEvent| matches!(e, AgentEvent::TokenDelta { .. });
    assert_eq!(events.iter().filter(|e| is_token(e)).count(), 200);
    let first = events.iter().position(is_token).unwrap();
    assert!(first > label_at(&events, "res:a_2"), "{events:#?}");
}

/// The rule also applies to the branch that holds the floor. The drain takes
/// the rest of its round.
#[tokio::test]
async fn flush_drops_the_deltas_of_the_floor_holder() {
    let par = ParallelAgent::new("par", "").branch(
        "a",
        Script::new(
            "a",
            vec![
                Step::Emit(open_round("a")),
                Step::Cancel,
                Step::Pause,
                Step::Emit(vec![token_delta(); 3]),
                Step::Emit(vec![
                    result_ev("a_1"),
                    result_ev("a_2"),
                    AgentEvent::RunCompleted {
                        usage: usage_total(1),
                    },
                ]),
            ],
        ),
    );

    let events = collect_within_5s(&par, ctx()).await;

    let deltas = events.iter().filter(|e| is_delta(e)).count();
    assert_eq!(
        deltas, 0,
        "the floor holder gives no delta after the cancel"
    );
    let got = labels(&events);
    for want in ["res:a_1", "res:a_2"] {
        assert!(got.iter().any(|l| l == want), "no {want}: {got:?}");
    }
    assert!(
        !got.iter().any(|l| l.starts_with("cancelled:")),
        "each call has its own result: {got:?}"
    );
    assert_ends_with_completed(&events);
}
