//! SMA-325 — ParallelAgent: concurrent branches, disjoint state keys,
//! deterministic final_output, collect-all failure.

#[path = "common/mod.rs"]
mod common;

use common::{
    assert_no_delta_and_the_round_of_b, assert_per_branch_order, assert_rounds_contiguous,
    assistant_msg, closing_a, collect_within_5s, four_messages, hanging, is_delta, label, label_at,
    labels, long_round, marker_count, msg_and_complete, open_round, owner_seq_events,
    owner_seq_items, projected_items, result_ev, run_all, short_round, token_delta, usage_total,
    with_paths, AlwaysReady, CancelThenPauseOnce, CancelWhenParked, HangAfter, Kind, MockAgent,
    MockModel, MockTool, ParkedAgent, PendingStopHook, Script, SelfWakeTimes, Step, StopCounter,
    DRAIN_BOUND, QUIET_BOUND, READY_ITEMS,
};
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, ContentPart, FinishReason, Item, LlmAgent,
    LoopAgent, ModelEvent, ParallelAgent, RunContext, RunError, RunResultStreaming,
    SequentialAgent, SwarmAgent, Tool,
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

// --- SMA-1135: each event names its branch ---

/// The text of a delta or of a message.
fn text_of(ev: &AgentEvent) -> Option<String> {
    match ev {
        AgentEvent::TokenDelta { text } | AgentEvent::ReasoningDelta { text } => Some(text.clone()),
        AgentEvent::MessageOutput {
            item: Item::AssistantMessage { content, .. },
        } => Some(
            content
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    }
}

/// Each delta and each message of a branch starts with the path of its source.
/// The JSON answer of a parallel agent names no branch, so it is left out.
fn assert_texts_start_with_their_path(events: &[AgentEvent]) {
    let mut checked = 0;
    for (path, ev) in with_paths(events) {
        let Some(text) = text_of(&ev).filter(|t| !t.starts_with('{')) else {
            continue;
        };
        checked += 1;
        assert!(!path.is_empty(), "{text:?} has the empty path");
        assert!(text.starts_with(&path), "{text:?} has the path {path:?}");
    }
    assert!(checked > 0, "no text: {events:#?}");
}

/// The events with the path `path`, in a form that a test can compare.
fn at_path(events: &[AgentEvent], path: &str) -> Vec<String> {
    with_paths(events)
        .iter()
        .filter(|(p, _)| p == path)
        .map(|(_, e)| format!("{e:?}"))
        .collect()
}

/// The events of `agent` when it runs with no parallel agent, as a branch
/// gives them: `AgentUpdated` first, no `RunStarted` and no `RunCompleted`.
async fn as_a_branch(agent: &dyn Agent<()>) -> Vec<String> {
    let first = AgentEvent::AgentUpdated {
        agent: agent.name().to_owned(),
    };
    let events = run_all(agent, ctx()).await;
    assert!(matches!(events[0], AgentEvent::RunStarted { .. }));
    assert_ends_with_completed(&events);
    std::iter::once(&first)
        .chain(&events[1..events.len() - 1])
        .map(|e| format!("{e:?}"))
        .collect()
}

fn stream_text(chunks: &[String]) -> Vec<ModelEvent> {
    chunks
        .iter()
        .map(|text| ModelEvent::TokenDelta { text: text.clone() })
        .collect()
}

fn usage_then_finish(reason: FinishReason) -> [ModelEvent; 2] {
    [
        ModelEvent::Usage {
            input_tokens: 1,
            output_tokens: 0,
            cached_input_tokens: None,
            cache_creation_input_tokens: None,
            reasoning_tokens: None,
        },
        ModelEvent::Finish { reason },
    ]
}

/// A model turn that streams `<owner> one` and `<owner> two`.
fn text_turn(owner: &str) -> Vec<ModelEvent> {
    let mut turn = stream_text(&[format!("{owner} one"), format!("{owner} two")]);
    turn.extend(usage_then_finish(FinishReason::Stop));
    turn
}

/// A model turn that streams text and a call of `tool`.
fn call_turn(owner: &str, tool: &str) -> Vec<ModelEvent> {
    let mut turn = stream_text(&[format!("{owner} let me"), format!("{owner} look")]);
    turn.push(ModelEvent::ToolCallDelta {
        call_id: "call-1".to_owned(),
        name: Some(tool.to_owned()),
        args_delta: "{}".to_owned(),
    });
    turn.extend(usage_then_finish(FinishReason::ToolCalls));
    turn
}

/// An agent with one tool round and then a text. Each text starts with `name`.
fn agent_with_a_tool_round(name: &str) -> LlmAgent<(), MockModel> {
    LlmAgent::builder::<()>()
        .name(name)
        .shared_model(MockModel::with_scripts(vec![
            call_turn(name, "look"),
            text_turn(name),
        ]))
        .shared_tool(MockTool::new("look", json!({"ok": true})) as std::sync::Arc<dyn Tool<()>>)
        .build()
}

fn text_agent(name: &str, turns: usize) -> LlmAgent<(), MockModel> {
    LlmAgent::builder::<()>()
        .name(name)
        .shared_model(MockModel::with_scripts(vec![text_turn(name); turns]))
        .build()
}

/// The last two events are the answer of the agent `par` and `RunCompleted`,
/// both with the empty path.
fn assert_ends_with_the_answer_of_par(events: &[AgentEvent]) {
    let all = with_paths(events);
    let [.., (answer_path, answer), (end_path, end)] = all.as_slice() else {
        panic!("too few events: {all:#?}");
    };
    assert!(
        label(answer).is_some_and(|l| l.starts_with("msg:par:{")),
        "{answer:?}"
    );
    assert!(matches!(end, AgentEvent::RunCompleted { .. }), "{end:?}");
    assert_eq!((answer_path.as_str(), end_path.as_str()), ("", ""));
}

#[tokio::test]
async fn each_event_has_the_path_of_its_branch() {
    let par = ParallelAgent::new("par", "")
        .add(agent_with_a_tool_round("a"))
        .add(agent_with_a_tool_round("b"));

    let events = run_all(&par, ctx()).await;

    assert_texts_start_with_their_path(&events);
    for key in ["a", "b"] {
        // The branch has all its events: deltas, `ModelUsage` and items.
        assert_eq!(
            at_path(&events, key),
            as_a_branch(&agent_with_a_tool_round(key)).await,
            "the events with the path {key}"
        );
    }
    assert_eq!(
        at_path(&events, "").len(),
        3,
        "only `RunStarted`, the answer and `RunCompleted` are from the agent: {events:#?}"
    );
    assert_ends_with_the_answer_of_par(&events);
}

#[tokio::test]
async fn one_agent_in_two_branches_has_two_paths() {
    let worker =
        |text: &'static str| MockAgent::new("worker", move |_| msg_and_complete("worker", text, 0));
    let par = ParallelAgent::new("par", "")
        .branch("x", worker("x done"))
        .branch("y", worker("y done"));

    let events = run_all(&par, ctx()).await;

    assert_texts_start_with_their_path(&events);
    for key in ["x", "y"] {
        assert_eq!(at_path(&events, key).len(), 2, "{key}: {events:#?}");
    }
    assert_ends_with_the_answer_of_par(&events);
}

#[tokio::test]
async fn a_nested_parallel_agent_gives_nested_paths() {
    let leaf =
        |text: &'static str| MockAgent::new("leaf", move |_| msg_and_complete("leaf", text, 0));
    let inner = ParallelAgent::new("inner", "")
        .branch("a", leaf("o/a done"))
        .branch("b", leaf("o/b done"));
    let par = ParallelAgent::new("par", "")
        .branch("o", inner)
        .branch("p", leaf("p done"));

    let events = run_all(&par, ctx()).await;

    assert_texts_start_with_their_path(&events);
    for (path, count) in [("o/a", 2), ("o/b", 2), ("p", 2)] {
        assert_eq!(at_path(&events, path).len(), count, "{path}: {events:#?}");
    }
    let of_o: Vec<_> = with_paths(&events)
        .into_iter()
        .filter(|(p, _)| p == "o")
        .map(|(_, e)| e)
        .collect();
    assert_eq!(common::agent_updated_names(&of_o), ["inner"]);
    assert_eq!(
        labels(&of_o),
        [r#"msg:inner:{"a":"o/a done","b":"o/b done"}"#]
    );
    assert_ends_with_the_answer_of_par(&events);
}

#[tokio::test]
async fn a_sequence_after_a_parallel_agent_has_the_empty_path() {
    let par = ParallelAgent::new("par", "")
        .add(text_agent("a", 1))
        .add(text_agent("b", 1));
    let seq = SequentialAgent::new("seq", "")
        .then(par)
        .then(text_agent("last", 1));

    let events = run_all(&seq, ctx()).await;

    let all = with_paths(&events);
    let answer = all
        .iter()
        .position(|(_, e)| label(e).is_some_and(|l| l.starts_with("msg:par:")))
        .expect("the answer of the parallel agent");
    let tail = &all[answer..];
    assert!(
        tail.iter()
            .any(|(_, e)| matches!(e, AgentEvent::TokenDelta { text } if text == "last one")),
        "{tail:#?}"
    );
    for (path, ev) in tail {
        assert_eq!(path, "", "{ev:?}");
    }
    let branches: std::collections::BTreeSet<_> =
        all[..answer].iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(branches.into_iter().collect::<Vec<_>>(), ["", "a", "b"]);
}

#[tokio::test]
async fn a_handoff_in_a_branch_keeps_the_path() {
    let triage = || {
        LlmAgent::builder::<()>()
            .name("a")
            .shared_model(MockModel::with_scripts(vec![call_turn(
                "a",
                "transfer_to_a_child",
            )]))
            .handoff(text_agent("a_child", 1))
            .build()
    };
    let par = ParallelAgent::new("par", "")
        .add(triage())
        .add(agent_with_a_tool_round("b"));

    let events = run_all(&par, ctx()).await;

    assert_texts_start_with_their_path(&events);
    let got = at_path(&events, "a");
    assert_eq!(got, as_a_branch(&triage()).await);
    assert!(
        got.iter().any(|e| e.contains("a_child one")),
        "the child of the handoff streamed: {got:#?}"
    );
    assert_ends_with_the_answer_of_par(&events);
}

#[tokio::test]
async fn a_failed_branch_ends_with_the_empty_path() {
    let bad = MockAgent::new("bad", |_| {
        vec![
            assistant_msg("bad", "bad text"),
            AgentEvent::RunFailed {
                error: "nope".to_owned(),
            },
        ]
    });
    let par = ParallelAgent::new("par", "").add(bad);

    let events = run_all(&par, ctx()).await;

    assert_texts_start_with_their_path(&events);
    let all = with_paths(&events);
    let (path, last) = all.last().unwrap();
    assert!(matches!(last, AgentEvent::RunFailed { .. }), "{last:?}");
    assert_eq!(path, "");
}

/// A branch whose `run` gives an error ends the agent at another `yield`.
#[tokio::test]
async fn a_branch_that_does_not_start_ends_with_the_empty_path() {
    struct NoStart;

    #[async_trait::async_trait]
    impl Agent<()> for NoStart {
        fn name(&self) -> &str {
            "no_start"
        }
        fn description(&self) -> &str {
            "gives an error at its start"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
            Err(AgentError::Other(anyhow::anyhow!("no start")))
        }
    }

    let events = run_all(&ParallelAgent::new("par", "").add(NoStart), ctx()).await;

    let all = with_paths(&events);
    let [.., (start_path, start), (end_path, end)] = all.as_slice() else {
        panic!("too few events: {all:#?}");
    };
    assert!(matches!(start, AgentEvent::AgentUpdated { .. }));
    assert!(matches!(end, AgentEvent::RunFailed { .. }));
    assert_eq!((start_path.as_str(), end_path.as_str()), ("no_start", ""));
}

#[tokio::test]
async fn a_run_with_no_parallel_agent_has_no_marker() {
    let swarm = SwarmAgent::builder()
        .name("swarm")
        .member(
            LlmAgent::builder::<()>()
                .name("first")
                .shared_model(MockModel::with_scripts(vec![call_turn(
                    "first",
                    "transfer_to_second",
                )]))
                .build(),
        )
        .member(text_agent("second", 1))
        .build()
        .unwrap();
    let agents: [&dyn Agent<()>; 4] = [
        &agent_with_a_tool_round("llm"),
        &SequentialAgent::new("seq", "")
            .then(text_agent("s1", 1))
            .then(text_agent("s2", 1)),
        &LoopAgent::new("loop", "", 2).then(text_agent("l", 2)),
        &swarm,
    ];
    for agent in agents {
        let events = run_all(agent, ctx()).await;
        assert!(events.iter().any(is_delta), "{}", agent.name());
        assert_eq!(marker_count(&events), 0, "{}: {events:#?}", agent.name());
    }
}

#[tokio::test]
async fn no_delta_after_a_cancel_on_a_marker() {
    let streaming = |name: &'static str| {
        Script::new(
            name,
            vec![Step::Emit(vec![
                AgentEvent::TokenDelta {
                    text: format!("{name} x"),
                };
                20
            ])],
        )
    };
    let par = ParallelAgent::new("par", "")
        .add(streaming("a"))
        .add(streaming("b"));
    let token = paigasus_helikon_core::CancellationToken::new();
    let mut stream = par
        .run(
            ctx().with_cancel(token.clone()),
            AgentInput::from_user_text("go"),
        )
        .await
        .unwrap();

    // Markers 1 and 2 come before an `AgentUpdated`. The others come before a
    // delta, because the branches give only deltas.
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev);
        if marker_count(&events) == 6 {
            token.cancel();
        }
    }

    let cancel_at = events
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, AgentEvent::BranchChanged { .. }))
        .nth(5)
        .map(|(i, _)| i)
        .expect("six markers");
    assert!(events[..cancel_at].iter().any(is_delta), "{events:#?}");
    assert!(
        !events[cancel_at..].iter().any(is_delta),
        "a delta comes after the cancel: {:#?}",
        &events[cancel_at..]
    );
}

/// `n` events that are not deltas, each after a marker with a new path. The
/// name in an event is the full path of the event.
fn marked_events(branch: &str, n: usize) -> Vec<AgentEvent> {
    (0..n)
        .flat_map(|i| {
            let inner = ["x", "y"][i % 2];
            [
                AgentEvent::BranchChanged {
                    path: vec![inner.to_owned()],
                },
                AgentEvent::AgentUpdated {
                    agent: format!("{branch}/{inner}"),
                },
            ]
        })
        .collect()
}

/// The number of `AgentUpdated` events that `marked_events` gave. Each one has
/// its path.
fn count_marked(events: &[AgentEvent]) -> usize {
    with_paths(events)
        .iter()
        .filter(|(path, ev)| match ev {
            AgentEvent::AgentUpdated { agent } if agent.contains('/') => {
                assert_eq!(path, agent);
                true
            }
            _ => false,
        })
        .count()
}

#[tokio::test]
async fn markers_take_no_place_in_the_drain() {
    // The pauses let the merge loop see the cancel before the first event.
    let par = ParallelAgent::new("par", "")
        .add(Script::new(
            "a",
            vec![
                Step::Cancel,
                Step::Pause,
                Step::Emit(marked_events("a", DRAIN_BOUND / 2)),
                Step::Hang,
            ],
        ))
        .add(Script::new(
            "b",
            vec![
                Step::Pause,
                Step::Emit(marked_events("b", DRAIN_BOUND / 2)),
                Step::Hang,
            ],
        ));

    let events = collect_within_5s(&par, ctx()).await;

    assert_eq!(count_marked(&events), DRAIN_BOUND);
    assert_no_terminal(&events);
}

/// `h` holds the floor of the outer agent, so the events of the nested agents
/// give no output. The outer agent then sees the cancel after `QUIET_BOUND`
/// items, and its drain takes the others.
#[tokio::test]
async fn nested_markers_take_no_place_in_the_drain() {
    let gates: [std::sync::Arc<tokio::sync::Notify>; 4] = Default::default();
    let leaf = |i: usize, key: &'static str, path: &str| {
        let events = (0..DRAIN_BOUND / 4)
            .map(|_| AgentEvent::AgentUpdated {
                agent: path.to_owned(),
            })
            .collect();
        Script::new(
            key,
            vec![
                Step::Wait(gates[i].clone()),
                Step::Cancel,
                Step::Emit(events),
                Step::Hang,
            ],
        )
    };
    let par = ParallelAgent::new("par", "")
        .add(
            ParallelAgent::new("n", "")
                .add(leaf(0, "a", "n/a"))
                .add(leaf(1, "b", "n/b")),
        )
        .add(
            ParallelAgent::new("m", "")
                .add(leaf(2, "a", "m/a"))
                .add(leaf(3, "b", "m/b")),
        )
        .add(hanging("h", &[&gates[0], &gates[1], &gates[2], &gates[3]]));

    let events = collect_within_5s(&par, ctx()).await;

    assert_eq!(count_marked(&events), DRAIN_BOUND);
    assert_no_terminal(&events);
}

/// The branch fires the token, then gives markers and nothing else. It counts
/// them. `READY_ITEMS` lets a drain with no bound end with a failed assertion.
struct OnlyMarkers(std::sync::Arc<std::sync::atomic::AtomicUsize>);

#[async_trait::async_trait]
impl Agent<()> for OnlyMarkers {
    fn name(&self) -> &str {
        "only_markers"
    }
    fn description(&self) -> &str {
        "fires the token, then gives only markers"
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<futures_util::stream::BoxStream<'static, AgentEvent>, AgentError> {
        let given = self.0.clone();
        Ok(Box::pin(async_stream::stream! {
            ctx.cancel().cancel();
            SelfWakeTimes(3).next().await;
            for _ in 0..READY_ITEMS {
                given.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                yield AgentEvent::BranchChanged { path: vec!["x".to_owned()] };
            }
        }))
    }
}

#[tokio::test]
async fn a_stream_of_only_markers_stops_the_drain() {
    let given = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let par = ParallelAgent::new("par", "").add(OnlyMarkers(given.clone()));

    let events = collect_within_5s(&par, ctx()).await;

    let n = given.load(std::sync::atomic::Ordering::SeqCst);
    assert!(n > QUIET_BOUND, "the drain took only {n} markers");
    assert!(n <= DRAIN_BOUND + 16, "the drain took {n} markers");
    assert_eq!(marker_count(&events), 1, "only the marker of the start");
    assert_no_terminal(&events);
}
