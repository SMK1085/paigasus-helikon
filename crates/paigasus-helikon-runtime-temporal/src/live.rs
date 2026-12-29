//! The wait of the client for a workflow run.
//!
//! [`await_run`] waits for the result, sends the cancel request of the caller
//! and, with a [`LiveTail`], polls the workflow for new events.

// Only the streamed run builds a `LiveTail`. It does not do that yet.
#![allow(dead_code)]

use std::convert::Infallible;
use std::time::Duration;

use async_trait::async_trait;
use paigasus_helikon_core::{AgentEvent, CancellationToken, RunError};
use temporalio_client::errors::WorkflowQueryError;
use temporalio_client::tonic::Code;
use tokio::sync::mpsc;

use crate::payloads::{DurableRunOutcome, LiveEventsPage};

/// The lowest permitted poll interval.
const POLL_FLOOR: Duration = Duration::from_millis(50);
/// The wait before the next try of a failed cancel request.
const CANCEL_RETRY: Duration = Duration::from_secs(1);
/// The number of handler failures in sequence that stops the polls.
const HANDLER_FAILURE_LIMIT: u32 = 3;

/// The limits of the interval between two polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LivePoll {
    pub(crate) min: Duration,
    pub(crate) max: Duration,
}

impl LivePoll {
    /// `min` is at least [`POLL_FLOOR`]. `max` is at least `min`.
    pub(crate) fn new(min: Duration, max: Duration) -> Self {
        let min = min.max(POLL_FLOOR);
        Self {
            min,
            max: max.max(min),
        }
    }
}

impl Default for LivePoll {
    fn default() -> Self {
        Self::new(Duration::from_millis(250), Duration::from_secs(2))
    }
}

/// Why a `live_events` query failed, by what the wait loop does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QueryFailure {
    /// The run is at its end.
    Ended,
    /// A later query cannot succeed.
    Permanent(String),
    /// The worker failed the query.
    HandlerFailed(String),
    /// A later query can succeed.
    Transient(String),
}

/// Sort a query error of the SDK.
pub(crate) fn classify(err: &WorkflowQueryError) -> QueryFailure {
    match err {
        WorkflowQueryError::NotFound(_) | WorkflowQueryError::Rejected { .. } => {
            QueryFailure::Ended
        }
        WorkflowQueryError::PayloadConversion(_) => QueryFailure::Permanent(err.to_string()),
        WorkflowQueryError::Rpc(status) => match status.code() {
            Code::PermissionDenied | Code::Unauthenticated | Code::Unimplemented => {
                QueryFailure::Permanent(err.to_string())
            }
            Code::InvalidArgument => QueryFailure::HandlerFailed(err.to_string()),
            _ => QueryFailure::Transient(err.to_string()),
        },
        // `WorkflowQueryError` is `#[non_exhaustive]`.
        _ => QueryFailure::Transient(err.to_string()),
    }
}

/// The operations of the wait loop on one workflow run.
#[async_trait]
pub(crate) trait WorkflowRun: Send + Sync {
    /// Wait for the outcome of the run.
    async fn result(&self) -> Result<DurableRunOutcome, RunError>;
    /// Request the cancellation of the run.
    async fn cancel(&self) -> Result<(), String>;
    /// Read the events after the first `offset` events.
    async fn live_events(&self, offset: u64) -> Result<LiveEventsPage, QueryFailure>;
}

/// Where the live events go, and which events went there.
pub(crate) struct LiveTail {
    pub(crate) poll: LivePoll,
    pub(crate) tx: mpsc::UnboundedSender<AgentEvent>,
    /// A serialized copy of each sent event.
    pub(crate) sent: Vec<serde_json::Value>,
}

/// Wait for the result of `run`.
///
/// A fired `cancel` token sends a cancel request. The loop tries a failed
/// request again. The wait and the polls continue until the result arrives.
/// The result has priority, and a pending request or query is then dropped.
pub(crate) async fn await_run<R: WorkflowRun + ?Sized>(
    run: &R,
    cancel: &CancellationToken,
    live: Option<&mut LiveTail>,
) -> Result<DurableRunOutcome, RunError> {
    // The two side futures never complete. Thus `select!` polls them in place
    // and does not start a request or a query again.
    let request_cancel = async {
        cancel.cancelled().await;
        let mut warned = false;
        while let Err(error) = run.cancel().await {
            // One warning is sufficient. A server outage can fail many tries.
            if warned {
                tracing::debug!(
                    target: "paigasus::runtime_temporal::live",
                    %error,
                    "the cancel request failed again"
                );
            } else {
                warned = true;
                tracing::warn!(
                    target: "paigasus::runtime_temporal::live",
                    %error,
                    "the cancel request failed; it is tried again"
                );
            }
            tokio::time::sleep(CANCEL_RETRY).await;
        }
        std::future::pending::<Infallible>().await
    };
    let polls = async {
        if let Some(tail) = live {
            poll_live(run, tail).await;
        }
        std::future::pending::<Infallible>().await
    };

    tokio::select! {
        biased;
        result = run.result() => result,
        never = request_cancel => match never {},
        never = polls => match never {},
    }
}

/// Poll for new events until a later poll cannot give more events.
async fn poll_live<R: WorkflowRun + ?Sized>(run: &R, tail: &mut LiveTail) {
    let LivePoll { min, max } = tail.poll;
    let mut interval = min;
    let mut wait = min;
    let mut handler_failures = 0;
    loop {
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        if tail.tx.is_closed() {
            return;
        }
        match run.live_events(tail.sent.len() as u64).await {
            Ok(page) if !page.events.is_empty() => {
                for event in page.events {
                    // The offset counts this list, so each sent event gets an entry.
                    // If the serialization fails, the entry is `Null`. The later
                    // comparison with the outcome then reports a difference.
                    let copy = serde_json::to_value(&event).unwrap_or_default();
                    if tail.tx.send(event).is_err() {
                        return;
                    }
                    tail.sent.push(copy);
                }
                handler_failures = 0;
                interval = min;
                wait = if page.has_more { Duration::ZERO } else { min };
                continue;
            }
            Ok(_) => handler_failures = 0,
            Err(QueryFailure::Ended) => {
                tracing::debug!(
                    target: "paigasus::runtime_temporal::live",
                    "the run is at its end; the polls stop"
                );
                return;
            }
            Err(QueryFailure::Permanent(error)) => {
                tracing::warn!(
                    target: "paigasus::runtime_temporal::live",
                    %error,
                    "the live events query failed; the other events arrive at the end of the run"
                );
                return;
            }
            Err(QueryFailure::HandlerFailed(error)) => {
                handler_failures += 1;
                if handler_failures == HANDLER_FAILURE_LIMIT {
                    tracing::warn!(
                        target: "paigasus::runtime_temporal::live",
                        %error,
                        "the worker failed the live events query; the other events arrive at the end of the run"
                    );
                    return;
                }
                tracing::debug!(
                    target: "paigasus::runtime_temporal::live",
                    %error,
                    "the worker failed the live events query"
                );
            }
            Err(QueryFailure::Transient(error)) => {
                handler_failures = 0;
                tracing::debug!(
                    target: "paigasus::runtime_temporal::live",
                    %error,
                    "the live events query failed"
                );
            }
        }
        interval = interval.saturating_mul(2).min(max);
        wait = interval;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use paigasus_helikon_core::TokenUsage;
    use temporalio_client::tonic::Status;
    use temporalio_common::data_converters::PayloadConversionError;
    use tokio::time::{sleep, Instant};

    use super::*;
    use crate::payloads::RunStatusPayload;

    #[derive(Clone)]
    enum Reply {
        Page(Vec<AgentEvent>, bool),
        Fail(QueryFailure),
        /// A page that arrives after a delay.
        Slow(Duration, Vec<AgentEvent>),
        Hang,
    }

    /// A scripted run. Times are milliseconds from the creation of the fake.
    struct Fake {
        start: Instant,
        result_after: Duration,
        /// The results of the cancel requests. Then each request succeeds.
        cancel_replies: Mutex<VecDeque<Result<(), String>>>,
        cancel_takes: Option<Duration>,
        cancel_hangs: bool,
        cancel_calls: Mutex<Vec<u128>>,
        /// The results of the queries. Then each query gets `fallback`.
        replies: Mutex<VecDeque<Reply>>,
        fallback: Reply,
        /// The time and the offset of each query.
        queries: Mutex<Vec<(u128, u64)>>,
    }

    impl Fake {
        fn new(result_after_ms: u64) -> Self {
            Self {
                start: Instant::now(),
                result_after: Duration::from_millis(result_after_ms),
                cancel_replies: Mutex::default(),
                cancel_takes: None,
                cancel_hangs: false,
                cancel_calls: Mutex::default(),
                replies: Mutex::default(),
                fallback: Reply::Page(Vec::new(), false),
                queries: Mutex::default(),
            }
        }

        fn replies(self, replies: impl IntoIterator<Item = Reply>) -> Self {
            self.replies.lock().unwrap().extend(replies);
            self
        }

        fn fallback(mut self, reply: Reply) -> Self {
            self.fallback = reply;
            self
        }

        fn elapsed(&self) -> u128 {
            self.start.elapsed().as_millis()
        }

        fn query_times(&self) -> Vec<u128> {
            self.queries.lock().unwrap().iter().map(|q| q.0).collect()
        }

        fn offsets(&self) -> Vec<u64> {
            self.queries.lock().unwrap().iter().map(|q| q.1).collect()
        }

        fn cancel_times(&self) -> Vec<u128> {
            self.cancel_calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl WorkflowRun for Fake {
        async fn result(&self) -> Result<DurableRunOutcome, RunError> {
            if !self.result_after.is_zero() {
                sleep(self.result_after).await;
            }
            Ok(DurableRunOutcome {
                status: RunStatusPayload::Cancelled,
                events: Vec::new(),
                usage: TokenUsage::default(),
            })
        }

        async fn cancel(&self) -> Result<(), String> {
            self.cancel_calls.lock().unwrap().push(self.elapsed());
            if self.cancel_hangs {
                std::future::pending::<()>().await;
            }
            if let Some(takes) = self.cancel_takes {
                sleep(takes).await;
            }
            self.cancel_replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(()))
        }

        async fn live_events(&self, offset: u64) -> Result<LiveEventsPage, QueryFailure> {
            self.queries.lock().unwrap().push((self.elapsed(), offset));
            let reply = self.replies.lock().unwrap().pop_front();
            match reply.unwrap_or_else(|| self.fallback.clone()) {
                Reply::Page(events, has_more) => Ok(LiveEventsPage { events, has_more }),
                Reply::Fail(failure) => Err(failure),
                Reply::Slow(delay, events) => {
                    sleep(delay).await;
                    Ok(LiveEventsPage {
                        events,
                        has_more: false,
                    })
                }
                Reply::Hang => std::future::pending().await,
            }
        }
    }

    fn event(turn: u32) -> AgentEvent {
        AgentEvent::TurnStarted { turn }
    }

    fn page(turns: &[u32]) -> Reply {
        Reply::Page(turns.iter().copied().map(event).collect(), false)
    }

    fn handler_failed() -> Reply {
        Reply::Fail(QueryFailure::HandlerFailed("no handler".to_owned()))
    }

    fn transient() -> Reply {
        Reply::Fail(QueryFailure::Transient("timeout".to_owned()))
    }

    fn tail() -> (LiveTail, mpsc::UnboundedReceiver<AgentEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let tail = LiveTail {
            poll: LivePoll::default(),
            tx,
            sent: Vec::new(),
        };
        (tail, rx)
    }

    async fn wait(run: &Fake, live: Option<&mut LiveTail>) {
        wait_with(run, &CancellationToken::new(), live).await;
    }

    async fn wait_with(run: &Fake, cancel: &CancellationToken, live: Option<&mut LiveTail>) {
        let outcome = await_run(run, cancel, live).await.expect("the run is Ok");
        assert!(matches!(outcome.status, RunStatusPayload::Cancelled));
    }

    fn fired() -> CancellationToken {
        let cancel = CancellationToken::new();
        cancel.cancel();
        cancel
    }

    fn turn_of(event: &AgentEvent) -> u32 {
        match event {
            AgentEvent::TurnStarted { turn } => *turn,
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[test]
    fn classify_maps_each_error() {
        let rpc = |code| classify(&WorkflowQueryError::Rpc(Status::new(code, "m")));

        assert_eq!(
            classify(&WorkflowQueryError::NotFound(Status::not_found("m"))),
            QueryFailure::Ended
        );
        assert_eq!(
            classify(&WorkflowQueryError::Rejected { status: None }),
            QueryFailure::Ended
        );
        assert!(matches!(
            rpc(Code::PermissionDenied),
            QueryFailure::Permanent(_)
        ));
        assert!(matches!(
            rpc(Code::Unauthenticated),
            QueryFailure::Permanent(_)
        ));
        assert!(matches!(
            rpc(Code::Unimplemented),
            QueryFailure::Permanent(_)
        ));
        assert!(matches!(
            classify(&WorkflowQueryError::PayloadConversion(
                PayloadConversionError::WrongEncoding
            )),
            QueryFailure::Permanent(_)
        ));
        assert!(matches!(
            rpc(Code::InvalidArgument),
            QueryFailure::HandlerFailed(_)
        ));
        assert!(matches!(rpc(Code::Unavailable), QueryFailure::Transient(_)));
        assert!(matches!(rpc(Code::Cancelled), QueryFailure::Transient(_)));
        assert!(matches!(
            classify(&WorkflowQueryError::Other("m".into())),
            QueryFailure::Transient(_)
        ));
    }

    #[test]
    fn poll_limits_are_applied() {
        let zero = LivePoll::new(Duration::ZERO, Duration::ZERO);
        assert_eq!(zero.min, Duration::from_millis(50));
        assert_eq!(zero.max, Duration::from_millis(50));

        let inverted = LivePoll::new(Duration::from_secs(1), Duration::from_millis(500));
        assert_eq!(inverted.min, Duration::from_secs(1));
        assert_eq!(inverted.max, Duration::from_secs(1));

        let default = LivePoll::default();
        assert_eq!(default.min, Duration::from_millis(250));
        assert_eq!(default.max, Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn result_wins_over_a_query_that_never_returns() {
        let run = Fake::new(1000).fallback(Reply::Hang);
        let (mut tail, _rx) = tail();
        wait(&run, Some(&mut tail)).await;
        assert_eq!(run.elapsed(), 1000);
        assert_eq!(run.query_times(), [250]);
    }

    #[tokio::test(start_paused = true)]
    async fn result_wins_over_a_cancel_that_never_returns() {
        let mut run = Fake::new(1000);
        run.cancel_hangs = true;
        wait_with(&run, &fired(), None).await;
        assert_eq!(run.elapsed(), 1000);
        assert_eq!(run.cancel_times(), [0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_ready_result_wins_over_a_fired_cancel() {
        let run = Fake::new(0);
        wait_with(&run, &fired(), None).await;
        assert!(run.cancel_times().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_ready_result_wins_over_a_due_poll() {
        let run = Fake::new(250);
        let (mut tail, _rx) = tail();
        wait(&run, Some(&mut tail)).await;
        assert!(run.query_times().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn no_live_tail_never_polls() {
        let run = Fake::new(60_000);
        wait(&run, None).await;
        assert!(run.query_times().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn events_arrive_in_order_with_growing_offsets() {
        let run = Fake::new(1000).replies([page(&[1, 2]), page(&[3])]);
        let (mut tail, mut rx) = tail();
        wait(&run, Some(&mut tail)).await;

        let mut received = Vec::new();
        while let Ok(event) = rx.try_recv() {
            received.push(turn_of(&event));
        }
        assert_eq!(received, [1, 2, 3]);
        assert_eq!(run.offsets()[..3], [0, 2, 3]);
        let sent: Vec<_> = [1, 2, 3]
            .map(|turn| serde_json::to_value(event(turn)).unwrap())
            .into();
        assert_eq!(tail.sent, sent);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_polls_back_off_and_reset() {
        let run = Fake::new(6000);
        let (mut tail_a, _rx) = tail();
        wait(&run, Some(&mut tail_a)).await;
        assert_eq!(run.query_times(), [250, 750, 1750, 3750, 5750]);

        let run = Fake::new(2600).replies([page(&[]), page(&[]), page(&[1])]);
        let (mut tail_b, _rx) = tail();
        wait(&run, Some(&mut tail_b)).await;
        assert_eq!(run.query_times(), [250, 750, 1750, 2000, 2500]);
    }

    #[tokio::test(start_paused = true)]
    async fn has_more_polls_at_once_only_after_events() {
        let run = Fake::new(1100).replies([
            Reply::Page(vec![event(1)], true),
            page(&[2]),
            Reply::Page(Vec::new(), true),
        ]);
        let (mut tail, _rx) = tail();
        wait(&run, Some(&mut tail)).await;
        assert_eq!(run.query_times(), [250, 250, 500, 1000]);
    }

    #[tokio::test(start_paused = true)]
    async fn three_handler_failures_stop_polling() {
        let run = Fake::new(60_000).fallback(handler_failed());
        let (mut tail, _rx) = tail();
        wait(&run, Some(&mut tail)).await;
        assert_eq!(run.query_times(), [250, 750, 1750]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_success_resets_the_failure_count() {
        for other in [page(&[]), page(&[1]), transient()] {
            let run = Fake::new(60_000)
                .replies([handler_failed(), handler_failed(), other])
                .fallback(handler_failed());
            let (mut tail, _rx) = tail();
            wait(&run, Some(&mut tail)).await;
            assert_eq!(run.query_times().len(), 6);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn permanent_and_ended_stop_at_once() {
        for failure in [
            QueryFailure::Permanent("denied".to_owned()),
            QueryFailure::Ended,
        ] {
            let run = Fake::new(60_000).replies([Reply::Fail(failure)]);
            let (mut tail, _rx) = tail();
            wait(&run, Some(&mut tail)).await;
            assert_eq!(run.query_times().len(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn transient_errors_never_stop() {
        let run = Fake::new(10_000).fallback(transient());
        let (mut tail, _rx) = tail();
        wait(&run, Some(&mut tail)).await;
        assert_eq!(run.query_times(), [250, 750, 1750, 3750, 5750, 7750, 9750]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_receiver_stops_polling() {
        let run = Fake::new(60_000).replies([page(&[1])]);
        let (mut tail, mut rx) = tail();
        tokio::join!(wait(&run, Some(&mut tail)), async move {
            rx.recv().await.expect("one event arrives");
        });
        assert_eq!(run.query_times(), [250]);
        assert_eq!(run.elapsed(), 60_000);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_cancel_is_tried_again() {
        let run = Fake::new(10_000);
        run.cancel_replies
            .lock()
            .unwrap()
            .extend([Err("unavailable".to_owned()), Err("unavailable".to_owned())]);
        wait_with(&run, &fired(), None).await;
        assert_eq!(run.cancel_times(), [0, 1000, 2000]);
    }

    #[tokio::test(start_paused = true)]
    async fn polls_do_not_restart_a_slow_cancel() {
        let mut run = Fake::new(5000);
        run.cancel_takes = Some(Duration::from_secs(3));
        let (mut tail, _rx) = tail();
        wait_with(&run, &fired(), Some(&mut tail)).await;
        assert_eq!(run.cancel_times(), [0]);
    }

    #[tokio::test(start_paused = true)]
    async fn polls_continue_after_a_cancel() {
        let run = Fake::new(1000);
        let (mut tail, _rx) = tail();
        wait_with(&run, &fired(), Some(&mut tail)).await;
        assert_eq!(run.cancel_times(), [0]);
        assert_eq!(run.query_times(), [250, 750]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancel_during_a_query_does_not_drop_the_query() {
        let slow = Reply::Slow(Duration::from_millis(400), vec![event(1)]);
        let run = Fake::new(1000).replies([slow]);
        let (mut tail, mut rx) = tail();
        let cancel = CancellationToken::new();
        tokio::join!(wait_with(&run, &cancel, Some(&mut tail)), async {
            sleep(Duration::from_millis(400)).await;
            cancel.cancel();
        });

        assert_eq!(run.cancel_times(), [400]);
        assert_eq!(turn_of(&rx.try_recv().expect("the page arrives")), 1);
        // The query ends at 650. The next one starts 250 ms later.
        assert_eq!(run.query_times(), [250, 900]);
        assert_eq!(run.offsets(), [0, 1]);
    }
}
