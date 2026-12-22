//! A `ParallelAgent` under a cancel and a timeout through `TokioRunner`
//! (SMA-979). Branch `a` starts a tool round whose tools never return. Branch
//! `b` can only answer after `a`'s tool started, so `b`'s message arrives
//! while `a` holds the floor and waits in the queue. The stored session must
//! keep each round together: `a`'s round is closed with synthetic results,
//! and `b`'s message comes after it.

#[path = "common/mod.rs"]
mod common;

use std::sync::Arc;

use paigasus_helikon_core::{ParallelAgent, RunError, RunInterrupt};
use tokio::sync::Notify;

use common::{
    gated_agent, hanging_agent, interrupt_text, last_failure, run_with_cancel, run_with_timeout,
    streamed_with_cancel, streamed_with_timeout, Fixture,
};

/// The labels stored for spec 16 and 17.
const EXPECTED: [&str; 6] = [
    "msg:a:a-head",
    "call:a_1",
    "call:a_2",
    "res:a_1:cancel",
    "res:a_2:cancel",
    "msg:b:b-text",
];

/// The `a1` round of the nested tests, closed with synthetic results.
const A1_ROUND: [&str; 5] = [
    "msg:a1:a1-head",
    "call:a1_1",
    "call:a1_2",
    "res:a1_1:cancel",
    "res:a1_2:cancel",
];

/// The parallel agent of spec 16 and 17: branch `a` hangs in its tool round,
/// branch `b` answers after `a`'s tool started.
fn flat_parallel() -> ParallelAgent<()> {
    let gate = Arc::new(Notify::new());
    ParallelAgent::new("par", "")
        .branch("a", hanging_agent("a", "a-head", ["a_1", "a_2"], &gate))
        .branch("b", gated_agent("b", "b-text", &gate))
}

/// The parallel agent of spec 18: branch `a` is an inner `ParallelAgent` with
/// the hanging `a1` and the gated `a2`; branch `b` is as in `flat_parallel`.
fn nested_parallel() -> ParallelAgent<()> {
    let gate = Arc::new(Notify::new());
    let inner = ParallelAgent::new("inner", "")
        .branch(
            "a1",
            hanging_agent("a1", "a1-head", ["a1_1", "a1_2"], &gate),
        )
        .branch("a2", gated_agent("a2", "a2-text", &gate));
    ParallelAgent::new("par", "")
        .branch("a", inner)
        .branch("b", gated_agent("b", "b-text", &gate))
}

/// Spec 18 assertions: the `a1` round is one closed block with no label of
/// another owner inside, and the messages of `a2` and `b` are stored.
fn assert_nested_rounds(labels: &[String]) {
    let round: Vec<String> = A1_ROUND.iter().map(|s| (*s).to_owned()).collect();
    assert!(
        labels.windows(round.len()).any(|w| w == round.as_slice()),
        "the a1 round must be closed directly after its calls, with nothing in between: {labels:?}"
    );
    for msg in ["msg:a2:a2-text", "msg:b:b-text"] {
        assert_eq!(
            labels.iter().filter(|l| *l == msg).count(),
            1,
            "{msg} must be stored once: {labels:?}"
        );
    }
    assert_eq!(labels.len(), 7, "no other label is stored: {labels:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stores_the_sibling_round_and_closes_the_open_round() {
    let fx = Fixture::new(&["b"]);
    let res = run_with_cancel(&flat_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_eq!(fx.labels().await, EXPECTED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stores_the_sibling_round_and_closes_the_open_round_streamed() {
    let fx = Fixture::new(&["b"]);
    let events = streamed_with_cancel(&flat_parallel(), &fx).await;
    assert_eq!(last_failure(&events), "run cancelled");
    assert_eq!(fx.labels().await, EXPECTED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_stores_the_sibling_round_and_closes_the_open_round() {
    let fx = Fixture::new(&["b"]);
    let res = run_with_timeout(&flat_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    assert!(fx.seen("b"), "b must stop before the deadline");
    assert_eq!(fx.labels().await, EXPECTED);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn timeout_stores_the_sibling_round_and_closes_the_open_round_streamed() {
    let fx = Fixture::new(&["b"]);
    let events = streamed_with_timeout(&flat_parallel(), &fx).await;
    assert_eq!(
        last_failure(&events),
        interrupt_text(RunInterrupt::TimedOut)
    );
    assert!(fx.seen("b"), "b must stop before the deadline");
    assert_eq!(fx.labels().await, EXPECTED);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_parallel_cancel_keeps_every_round_together() {
    let fx = Fixture::new(&["b", "a2"]);
    let res = run_with_cancel(&nested_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Cancelled)), "got {res:?}");
    assert_nested_rounds(&fx.labels().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_parallel_timeout_keeps_every_round_together() {
    let fx = Fixture::new(&["b", "a2"]);
    let res = run_with_timeout(&nested_parallel(), &fx).await;
    assert!(matches!(res, Err(RunError::Timeout)), "got {res:?}");
    assert!(fx.seen("b"), "b must stop before the deadline");
    assert!(fx.seen("a2"), "a2 must stop before the deadline");
    assert_nested_rounds(&fx.labels().await);
    assert!(
        !fx.caller.is_cancelled(),
        "a timeout must not fire the caller token"
    );
}
