//! The client side of one workflow run.
//!
//! [`await_run`] waits for the result, sends the cancel request of the caller
//! and, with a [`LiveTail`], polls the workflow for new events.
//!
//! [`drive`] is the task of a streamed run. It sends the events to the channel
//! that [`guarded_stream`] reads.

use std::convert::Infallible;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt as _};
use paigasus_helikon_core::{
    AgentEvent, CancellationToken, FailureSlot, RunError, RunErrorSlot, Session, SessionRecorder,
};
use temporalio_client::errors::{WorkflowInteractionError, WorkflowQueryError};
use temporalio_client::tonic::Code;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::claim_check::error::has_transient_store_error;
use crate::error::outcome_to_run_result;
use crate::outage::{wait_result, OutagePolicy, RunIds, WaitFailure};
use crate::payloads::{DurableRunOutcome, LiveEventsPage};
use crate::runner::{finalize, record_and_finalize, seal_events};

/// The lowest permitted poll interval.
const POLL_FLOOR: Duration = Duration::from_millis(50);
/// The wait before the next try of a failed cancel request.
const CANCEL_RETRY: Duration = Duration::from_secs(1);
/// The shortest time from the first permanent cancel failure until the requests
/// stop. A longer outage limit makes this time longer.
const CANCEL_PERMANENT_MIN: Duration = Duration::from_secs(30);
/// The number of handler failures in sequence that stops the polls.
const HANDLER_FAILURE_LIMIT: u32 = 3;
/// The error of a stream whose task stopped with no terminal event.
const TASK_ENDED: &str = "temporal run task ended before the run finished";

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
        // The claim-check codec of the client could not reach its blob store.
        WorkflowQueryError::PayloadConversion(_) if has_transient_store_error(err) => {
            QueryFailure::Transient(err.to_string())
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

/// Why a cancel request failed, by what the wait loop does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CancelFailure {
    /// The server refused the request. A server that starts, or a proxy without
    /// a backend, can do this for some time.
    Permanent(String),
    /// A later request can succeed.
    Transient(String),
}

/// Sort a cancel error of the SDK.
pub(crate) fn classify_cancel(err: &WorkflowInteractionError) -> CancelFailure {
    let message = err.to_string();
    match err {
        WorkflowInteractionError::NotFound(_) => CancelFailure::Permanent(message),
        WorkflowInteractionError::Rpc(status) => match status.code() {
            Code::NotFound
            | Code::AlreadyExists
            | Code::PermissionDenied
            | Code::Unimplemented
            | Code::InvalidArgument => CancelFailure::Permanent(message),
            // `Unauthenticated` is here too, because a token can be renewed.
            _ => CancelFailure::Transient(message),
        },
        // `WorkflowInteractionError` is `#[non_exhaustive]`.
        _ => CancelFailure::Transient(message),
    }
}

/// The operations of the wait loop on one workflow run.
#[async_trait]
pub(crate) trait WorkflowRun: Send + Sync {
    /// Wait for the outcome of the run.
    ///
    /// With `sdk_retries`, the SDK uses the retry options of the connection.
    /// Without it, the SDK makes only a few tries.
    async fn result(&self, sdk_retries: bool) -> Result<DurableRunOutcome, WaitFailure>;
    /// Ask the server one time for the state of the run.
    async fn probe(&self) -> Result<(), WaitFailure>;
    /// The ids of the run.
    fn ids(&self) -> RunIds;
    /// Request the cancellation of the run.
    /// Each try of one run has the same `request_id`.
    async fn cancel(&self, request_id: &str) -> Result<(), CancelFailure>;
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
/// A fired `cancel` token sends a cancel request ([`send_cancel`]). The wait
/// and the polls continue until the result arrives, or until an outage reaches
/// its limit ([`wait_result`]). The request and the polls keep their state
/// during an outage.
/// The result has priority, and a pending request or query is then dropped.
pub(crate) async fn await_run<R: WorkflowRun + ?Sized>(
    run: &R,
    cancel: &CancellationToken,
    outage: OutagePolicy,
    live: Option<&mut LiveTail>,
) -> Result<DurableRunOutcome, RunError> {
    // The two side futures never complete. Thus `select!` polls them in place
    // and does not start a request or a query again.
    let request_cancel = async {
        cancel.cancelled().await;
        send_cancel(run, outage.limit).await;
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
        result = wait_result(run, outage) => result,
        never = request_cancel => match never {},
        never = polls => match never {},
    }
}

/// Send the cancel request of one run.
///
/// The function returns after a request that succeeds, or after a period of
/// permanent failures in sequence. This period is `outage_limit`, but not less
/// than [`CANCEL_PERMANENT_MIN`]. The wait for the result continues for the full
/// limit, and a lost request would let a cancelled run complete.
async fn send_cancel<R: WorkflowRun + ?Sized>(run: &R, outage_limit: Duration) {
    let permanent_limit = outage_limit.max(CANCEL_PERMANENT_MIN);
    // All tries have one id, so the server can see that they are one request.
    let request_id = uuid::Uuid::new_v4().to_string();
    let mut warned = false;
    let mut permanent_since = None;
    while let Err(failure) = run.cancel(&request_id).await {
        let error = match failure {
            CancelFailure::Permanent(error) => {
                let since: Instant = *permanent_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= permanent_limit {
                    tracing::warn!(
                        target: "paigasus::runtime_temporal::live",
                        %error,
                        "the cancel request failed; no more cancel requests are sent"
                    );
                    return;
                }
                error
            }
            CancelFailure::Transient(error) => {
                permanent_since = None;
                error
            }
        };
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

/// What [`drive`] needs for one streamed run.
pub(crate) struct StreamedRun<C> {
    /// The run context of the caller. The task holds it until the end of the run.
    pub(crate) context: C,
    pub(crate) session: Arc<dyn Session>,
    pub(crate) recorder: Arc<Mutex<SessionRecorder>>,
    pub(crate) cancel: CancellationToken,
    pub(crate) failure: FailureSlot,
    pub(crate) run_error: RunErrorSlot,
    pub(crate) outage: OutagePolicy,
    pub(crate) tail: LiveTail,
}

/// The task of one streamed run: [`deliver`], then the end of the stream.
///
/// The stream ends only after the release of the session and of the context.
/// This is also true after a failure and after a panic.
pub(crate) async fn drive<R, F, C>(start: F, run: StreamedRun<C>)
where
    C: Send,
    R: WorkflowRun,
    F: Future<Output = Result<R, RunError>> + Send,
{
    // Release order: this sender must be the last value. `deliver` owns all
    // other values, and its future is gone at the end of this `await`.
    let stream_open = run.tail.tx.clone();
    deliver(start, run).await;
    drop(stream_open);
}

/// Start, wait, finalize, then send the rest.
///
/// The session gets only the events of the outcome. The write attempt ends before
/// the consumer can see the terminal event; a failed write is only logged. A dropped stream does not stop the run.
async fn deliver<R, F, C>(start: F, run: StreamedRun<C>)
where
    C: Send,
    R: WorkflowRun,
    F: Future<Output = Result<R, RunError>> + Send,
{
    let StreamedRun {
        context,
        session,
        recorder,
        cancel,
        failure,
        run_error,
        outage,
        mut tail,
    } = run;

    // The start does not race the cancel token. `await_run` sends the cancel
    // request for a token that fired during the start.
    let outcome = match start.await {
        Ok(run) => await_run(&run, &cancel, outage, Some(&mut tail)).await,
        Err(error) => Err(error),
    };

    let (mut rest, result) = match outcome {
        Ok(mut outcome) => {
            record_and_finalize(&session, &recorder, &outcome.events).await;
            // `seal_events` does not read the events of the result.
            let events = std::mem::take(&mut outcome.events);
            let (rest, differs) = remaining(&tail.sent, events);
            if differs {
                tracing::warn!(
                    target: "paigasus::runtime_temporal::live",
                    "the sent live events differ from the run outcome; the stream can have a gap or a duplicate"
                );
            }
            (rest, outcome_to_run_result(outcome))
        }
        Err(error) => {
            finalize(&session, &recorder).await;
            (Vec::new(), Err(error))
        }
    };

    seal_events(&mut rest, result, &failure, &run_error);
    for event in rest {
        // The consumer can be gone. That is not an error.
        if tail.tx.send(event).is_err() {
            break;
        }
    }

    // Release order: first the recorder and the session, then the context. The
    // context can hold a guard of the caller.
    drop(recorder);
    drop(session);
    drop(context);
}

/// The events to send after the outcome, and whether `sent` differs from the log.
///
/// A terminal event at the end of the log is always in the result.
pub(crate) fn remaining(
    sent: &[serde_json::Value],
    mut events: Vec<AgentEvent>,
) -> (Vec<AgentEvent>, bool) {
    let terminal = events.last().is_some_and(AgentEvent::is_terminal);
    let end = events.len() - usize::from(terminal);
    let differs = sent.len() > end
        || sent
            .iter()
            .zip(&events)
            .any(|(sent, event)| serde_json::to_value(event).ok().as_ref() != Some(sent));
    (events.split_off(sent.len().min(end)), differs)
}

/// Adds one `RunFailed` if the channel closes with no terminal event.
pub(crate) fn guarded_stream(
    rx: mpsc::UnboundedReceiver<AgentEvent>,
) -> BoxStream<'static, AgentEvent> {
    // The state is `None` after the added event. The flag is `true` after a
    // terminal event.
    stream::unfold(Some((rx, false)), |state| async move {
        let (mut rx, ended) = state?;
        match rx.recv().await {
            Some(event) => {
                let ended = ended || event.is_terminal();
                Some((event, Some((rx, ended))))
            }
            None if ended => None,
            None => {
                let error = TASK_ENDED.to_owned();
                Some((AgentEvent::RunFailed { error }, None))
            }
        }
    })
    // `unfold` panics on a poll after its end.
    .fuse()
    .boxed()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::panic::AssertUnwindSafe;

    use futures_util::FutureExt as _;

    use paigasus_helikon_core::{
        AgentError, AgentInput, ContentPart, ConversationSnapshot, Item, MemorySession,
        RunInterrupt, RunResult, RunResultStreaming, SequenceId, SessionError, SessionEvent,
        TokenUsage,
    };
    use temporalio_client::tonic::Status;
    use temporalio_common::data_converters::PayloadConversionError;
    use tokio::time::{sleep, sleep_until};

    use super::*;
    use crate::claim_check::error::{Cause, ClaimCheckError, Operation};
    use crate::error::{ErrorKindPayload, OutcomeUnknownReason, RunOutcomeUnknown};
    use crate::payloads::{FinalOutputPayload, RunStatusPayload};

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
        cancel_replies: Mutex<VecDeque<Result<(), CancelFailure>>>,
        cancel_ids: Mutex<Vec<String>>,
        cancel_takes: Option<Duration>,
        cancel_hangs: bool,
        cancel_calls: Mutex<Vec<u128>>,
        /// The results of the queries. Then each query gets `fallback`.
        replies: Mutex<VecDeque<Reply>>,
        fallback: Reply,
        /// The time and the offset of each query.
        queries: Mutex<Vec<(u128, u64)>>,
        /// The result of the run. Without it, the run is cancelled with no events.
        outcome: Mutex<Option<Result<DurableRunOutcome, WaitFailure>>>,
        /// The time of a transient failure of the first wait.
        outage_at: Mutex<Option<Duration>>,
        /// The number of probes that fail. Each later probe succeeds.
        failed_probes: Mutex<usize>,
    }

    impl Fake {
        fn new(result_after_ms: u64) -> Self {
            Self {
                start: Instant::now(),
                result_after: Duration::from_millis(result_after_ms),
                cancel_replies: Mutex::default(),
                cancel_ids: Mutex::default(),
                cancel_takes: None,
                cancel_hangs: false,
                cancel_calls: Mutex::default(),
                replies: Mutex::default(),
                fallback: Reply::Page(Vec::new(), false),
                queries: Mutex::default(),
                outcome: Mutex::default(),
                outage_at: Mutex::default(),
                failed_probes: Mutex::default(),
            }
        }

        /// The first wait fails at `at_ms`, and then the first `failed_probes` probes.
        fn outage(self, at_ms: u64, failed_probes: usize) -> Self {
            *self.outage_at.lock().unwrap() = Some(Duration::from_millis(at_ms));
            *self.failed_probes.lock().unwrap() = failed_probes;
            self
        }

        fn outcome(self, outcome: Result<DurableRunOutcome, WaitFailure>) -> Self {
            *self.outcome.lock().unwrap() = Some(outcome);
            self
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
        async fn result(&self, _sdk_retries: bool) -> Result<DurableRunOutcome, WaitFailure> {
            let outage_at = self.outage_at.lock().unwrap().take();
            if let Some(at) = outage_at {
                sleep_until(self.start + at).await;
                return Err(unavailable());
            }
            if !self.result_after.is_zero() {
                sleep_until(self.start + self.result_after).await;
            }
            let scripted = self.outcome.lock().unwrap().take();
            scripted.unwrap_or_else(|| outcome(RunStatusPayload::Cancelled, Vec::new()))
        }

        async fn probe(&self) -> Result<(), WaitFailure> {
            let mut left = self.failed_probes.lock().unwrap();
            if *left == 0 {
                return Ok(());
            }
            *left -= 1;
            Err(unavailable())
        }

        fn ids(&self) -> RunIds {
            RunIds {
                workflow_id: "w".to_owned(),
                run_id: Some("r".to_owned()),
            }
        }

        async fn cancel(&self, request_id: &str) -> Result<(), CancelFailure> {
            self.cancel_ids.lock().unwrap().push(request_id.to_owned());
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

    /// `drive` takes the run by value, and a test reads the fake after it.
    #[async_trait]
    impl WorkflowRun for &Fake {
        async fn result(&self, sdk_retries: bool) -> Result<DurableRunOutcome, WaitFailure> {
            (**self).result(sdk_retries).await
        }

        async fn probe(&self) -> Result<(), WaitFailure> {
            (**self).probe().await
        }

        fn ids(&self) -> RunIds {
            (**self).ids()
        }

        async fn cancel(&self, request_id: &str) -> Result<(), CancelFailure> {
            (**self).cancel(request_id).await
        }

        async fn live_events(&self, offset: u64) -> Result<LiveEventsPage, QueryFailure> {
            (**self).live_events(offset).await
        }
    }

    fn outcome(
        status: RunStatusPayload,
        events: Vec<AgentEvent>,
    ) -> Result<DurableRunOutcome, WaitFailure> {
        Ok(DurableRunOutcome {
            status,
            events,
            usage: TokenUsage::default(),
        })
    }

    fn unavailable() -> WaitFailure {
        WaitFailure::Transient("unavailable".to_owned())
    }

    /// A policy with no random factor.
    fn policy(limit_secs: u64) -> OutagePolicy {
        OutagePolicy {
            limit: Duration::from_secs(limit_secs),
            pause_factor: 1.0,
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
        wait_with_policy(run, cancel, policy(300), live).await;
    }

    async fn wait_with_policy(
        run: &Fake,
        cancel: &CancellationToken,
        outage: OutagePolicy,
        live: Option<&mut LiveTail>,
    ) {
        let outcome = await_run(run, cancel, outage, live)
            .await
            .expect("the run is Ok");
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
        let store = |cause| {
            let error = ClaimCheckError::new(Operation::Get, None, cause);
            classify(&WorkflowQueryError::PayloadConversion(
                PayloadConversionError::EncodingError(Box::new(error)),
            ))
        };
        assert!(matches!(store(Cause::Store), QueryFailure::Transient(_)));
        assert!(matches!(
            store(Cause::Integrity),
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
        let unavailable = || Err(CancelFailure::Transient("unavailable".to_owned()));
        run.cancel_replies
            .lock()
            .unwrap()
            .extend([unavailable(), unavailable()]);
        wait_with(&run, &fired(), None).await;
        assert_eq!(run.cancel_times(), [0, 1000, 2000]);
        let ids = run.cancel_ids.lock().unwrap().clone();
        assert_eq!(ids, vec![ids[0].clone(); 3], "one request id for all tries");
    }

    fn denied() -> Result<(), CancelFailure> {
        Err(CancelFailure::Permanent("denied".to_owned()))
    }

    fn seconds(range: impl Iterator<Item = u128>) -> Vec<u128> {
        range.map(|second| second * 1000).collect()
    }

    /// The times of the cancel requests of a run of 60 s that refuses each one.
    async fn refused_cancel_times(outage: OutagePolicy) -> Vec<u128> {
        let run = Fake::new(60_000);
        let replies = std::iter::repeat_with(denied).take(100);
        run.cancel_replies.lock().unwrap().extend(replies);
        wait_with_policy(&run, &fired(), outage, None).await;
        assert_eq!(run.elapsed(), 60_000, "the wait continues to the result");
        run.cancel_times()
    }

    #[tokio::test(start_paused = true)]
    async fn permanent_cancel_failures_stop_after_thirty_seconds() {
        for limit in [0, 10, 30] {
            let times = refused_cancel_times(policy(limit)).await;
            assert_eq!(times, seconds(0..=30), "limit {limit} s");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn permanent_cancel_failures_stop_after_a_longer_outage_limit() {
        let times = refused_cancel_times(policy(45)).await;
        assert_eq!(times, seconds(0..=45));
    }

    #[tokio::test(start_paused = true)]
    async fn the_largest_limit_never_stops_the_cancel_requests() {
        let outage = OutagePolicy {
            limit: Duration::MAX,
            pause_factor: 1.0,
        };
        // The result arrives at 60 s and wins over the request at that time.
        assert_eq!(refused_cancel_times(outage).await, seconds(0..=59));
    }

    #[tokio::test(start_paused = true)]
    async fn a_transient_failure_clears_the_permanent_time() {
        let run = Fake::new(60_000);
        let denials = || std::iter::repeat_with(denied).take(20);
        let unavailable = Err(CancelFailure::Transient("unavailable".to_owned()));
        let replies = denials().chain([unavailable]).chain(denials());
        run.cancel_replies.lock().unwrap().extend(replies);
        wait_with_policy(&run, &fired(), policy(30), None).await;
        // The request at 41 s succeeds.
        assert_eq!(run.cancel_times(), seconds(0..=41));
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancel_before_an_outage_is_sent_one_time() {
        let run = Fake::new(10_000).outage(400, 3);
        wait_with(&run, &fired(), None).await;
        assert_eq!(run.cancel_times(), [0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancel_during_an_outage_is_tried_again() {
        // The outage is from 400 ms to 7400 ms.
        let run = Fake::new(10_000).outage(400, 3);
        run.cancel_replies.lock().unwrap().extend([
            denied(),
            Err(CancelFailure::Transient("unavailable".to_owned())),
        ]);
        let cancel = CancellationToken::new();
        tokio::join!(wait_with(&run, &cancel, None), async {
            sleep(Duration::from_secs(1)).await;
            cancel.cancel();
        });
        assert_eq!(run.cancel_times(), [1000, 2000, 3000]);
        let ids = run.cancel_ids.lock().unwrap().clone();
        assert_eq!(ids, vec![ids[0].clone(); 3], "one request id for all tries");
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancel_refused_for_forty_seconds_of_an_outage_arrives() {
        // The outage is from 400 ms to 45,400 ms.
        let run = Fake::new(50_000).outage(400, 7);
        let replies = std::iter::repeat_with(denied).take(40);
        run.cancel_replies.lock().unwrap().extend(replies);
        let cancel = CancellationToken::new();
        tokio::join!(wait_with(&run, &cancel, None), async {
            sleep(Duration::from_secs(1)).await;
            cancel.cancel();
        });
        // The request at 41 s succeeds.
        assert_eq!(run.cancel_times(), seconds(1..=41));
        assert_eq!(run.elapsed(), 50_000);
    }

    #[tokio::test(start_paused = true)]
    async fn a_query_in_progress_survives_an_outage() {
        let slow = Reply::Slow(Duration::from_secs(3), vec![event(1)]);
        // The query is from 250 ms to 3250 ms, the outage from 400 ms to 1400 ms.
        let run = Fake::new(4500).outage(400, 1).replies([slow]);
        let (mut tail, mut rx) = tail();
        wait(&run, Some(&mut tail)).await;
        assert_eq!(turn_of(&rx.try_recv().expect("the page arrives")), 1);
        assert_eq!(run.query_times(), [250, 3500, 4000]);
        assert_eq!(run.offsets(), [0, 1, 1]);
    }

    #[test]
    fn classify_cancel_maps_each_code() {
        let classify =
            |code| classify_cancel(&WorkflowInteractionError::Rpc(Status::new(code, "m")));
        for code in [
            Code::NotFound,
            Code::AlreadyExists,
            Code::PermissionDenied,
            Code::Unimplemented,
            Code::InvalidArgument,
        ] {
            assert!(
                matches!(classify(code), CancelFailure::Permanent(_)),
                "{code:?}"
            );
        }
        for code in [
            Code::Cancelled,
            Code::Unknown,
            Code::DeadlineExceeded,
            Code::ResourceExhausted,
            Code::FailedPrecondition,
            Code::Aborted,
            Code::OutOfRange,
            Code::Internal,
            Code::Unavailable,
            Code::DataLoss,
            Code::Unauthenticated,
        ] {
            assert!(
                matches!(classify(code), CancelFailure::Transient(_)),
                "{code:?}"
            );
        }
        assert!(matches!(
            classify_cancel(&WorkflowInteractionError::NotFound(Status::not_found("m"))),
            CancelFailure::Permanent(_)
        ));
        assert!(matches!(
            classify_cancel(&WorkflowInteractionError::Other("m".into())),
            CancelFailure::Transient(_)
        ));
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

    // ---- the detached run task and its stream --------------------------------

    fn completed() -> RunStatusPayload {
        RunStatusPayload::Completed(FinalOutputPayload {
            content: vec![ContentPart::Text {
                text: "done".to_owned(),
            }],
            usage: TokenUsage::default(),
        })
    }

    fn run_completed() -> AgentEvent {
        AgentEvent::RunCompleted {
            usage: TokenUsage::default(),
        }
    }

    fn tool_call(call_id: &str) -> AgentEvent {
        AgentEvent::ToolCallItem {
            item: Item::ToolCall {
                call_id: call_id.to_owned(),
                name: "lookup".to_owned(),
                args: serde_json::json!({}),
            },
        }
    }

    fn tool_output(call_id: &str) -> AgentEvent {
        AgentEvent::ToolOutputItem {
            item: Item::ToolResult {
                call_id: call_id.to_owned(),
                content: Vec::new(),
            },
        }
    }

    /// A full log of a completed run with two tool calls.
    fn full_log() -> Vec<AgentEvent> {
        vec![
            tool_call("c1"),
            tool_output("c1"),
            tool_call("c2"),
            tool_output("c2"),
            run_completed(),
        ]
    }

    fn polled(events: &[AgentEvent]) -> Reply {
        Reply::Page(events.to_vec(), false)
    }

    fn json(events: &[AgentEvent]) -> Vec<serde_json::Value> {
        events
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .collect()
    }

    /// The kind and the call id of each session event.
    async fn session_log(session: &dyn Session) -> Vec<String> {
        session
            .events(None)
            .await
            .unwrap()
            .iter()
            .map(|event| match event {
                SessionEvent::UserMessage { .. } => "user".to_owned(),
                SessionEvent::ToolCalled { call_id, .. } => format!("called {call_id}"),
                SessionEvent::ToolReturned { call_id, .. } => format!("returned {call_id}"),
                other => panic!("unexpected session event {other:?}"),
            })
            .collect()
    }

    const FULL_SESSION: [&str; 5] = [
        "user",
        "called c1",
        "returned c1",
        "called c2",
        "returned c2",
    ];

    fn streamed(
        session: Arc<dyn Session>,
    ) -> (StreamedRun<()>, mpsc::UnboundedReceiver<AgentEvent>) {
        let mut recorder = SessionRecorder::new("a");
        recorder.record_input(&AgentInput::from_user_text("q").messages);
        let (tail, rx) = tail();
        let run = StreamedRun {
            context: (),
            session,
            recorder: Arc::new(Mutex::new(recorder)),
            cancel: CancellationToken::new(),
            failure: FailureSlot::new(),
            run_error: RunErrorSlot::new(),
            outage: policy(300),
            tail,
        };
        (run, rx)
    }

    /// Drive `fake` to its end. Return the stream items and the session log.
    async fn delivered(fake: &Fake) -> (Vec<AgentEvent>, Vec<String>) {
        let session = Arc::new(MemorySession::new());
        let (run, rx) = streamed(session.clone());
        let (_, events) = tokio::join!(
            drive(async { Ok(fake) }, run),
            guarded_stream(rx).collect::<Vec<_>>()
        );
        (events, session_log(session.as_ref()).await)
    }

    async fn collected(fake: &Fake) -> (Result<RunResult, RunError>, Vec<String>) {
        collected_with(fake, policy(300)).await
    }

    async fn collected_with(
        fake: &Fake,
        outage: OutagePolicy,
    ) -> (Result<RunResult, RunError>, Vec<String>) {
        let session = Arc::new(MemorySession::new());
        let (mut run, rx) = streamed(session.clone());
        run.outage = outage;
        let streaming = RunResultStreaming::with_failure(guarded_stream(rx), run.failure.clone())
            .with_run_error(run.run_error.clone());
        let (_, result) = tokio::join!(drive(async { Ok(fake) }, run), streaming.collect());
        (result, session_log(session.as_ref()).await)
    }

    fn assert_remaining(sent: &[AgentEvent], rest: &[AgentEvent], differs: bool) {
        let log = vec![event(0), event(1), run_completed()];
        let (actual, actual_differs) = remaining(&json(sent), log);
        assert_eq!(json(&actual), json(rest), "sent: {sent:?}");
        assert_eq!(actual_differs, differs, "sent: {sent:?}");
    }

    #[test]
    fn remaining_gives_the_events_after_the_sent_prefix() {
        assert_remaining(&[event(0)], &[event(1), run_completed()], false);
        assert_remaining(&[], &[event(0), event(1), run_completed()], false);
        assert_remaining(&[event(0), event(1)], &[run_completed()], false);
    }

    #[test]
    fn remaining_reports_a_difference() {
        assert_remaining(&[event(7)], &[event(1), run_completed()], true);
        assert_remaining(&[event(0), event(1), event(2)], &[run_completed()], true);
        assert_remaining(
            &[event(0), event(1), event(2), event(3)],
            &[run_completed()],
            true,
        );
    }

    #[test]
    fn remaining_of_a_log_with_no_terminal() {
        let (rest, differs) = remaining(&json(&[event(0), event(1)]), vec![event(0)]);
        assert!(rest.is_empty());
        assert!(differs);
    }

    #[tokio::test(start_paused = true)]
    async fn streamed_events_equal_the_outcome_events() {
        let log = full_log();
        // The result arrives before the first poll, between the polls and after them.
        for (result_after, queries) in [(100, 0), (400, 1), (2000, 4)] {
            let fake = Fake::new(result_after)
                .replies([polled(&log[..2]), polled(&log[2..4])])
                .outcome(outcome(completed(), log.clone()));
            let (events, session) = delivered(&fake).await;
            assert_eq!(fake.query_times().len(), queries, "at {result_after}");
            assert_eq!(json(&events), json(&log), "at {result_after}");
            assert_eq!(session, FULL_SESSION, "at {result_after}");
        }
    }

    /// A session whose append takes one second.
    #[derive(Default)]
    struct SlowSession(MemorySession);

    #[async_trait]
    impl Session for SlowSession {
        async fn append(&self, events: &[SessionEvent]) -> Result<(), SessionError> {
            sleep(Duration::from_secs(1)).await;
            self.0.append(events).await
        }

        async fn events(
            &self,
            since: Option<SequenceId>,
        ) -> Result<Vec<SessionEvent>, SessionError> {
            self.0.events(since).await
        }

        async fn snapshot(&self) -> Result<ConversationSnapshot, SessionError> {
            self.0.snapshot().await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn session_is_written_before_the_terminal_is_visible() {
        let log = full_log();
        let fake = Fake::new(400)
            .replies([polled(&log[..2])])
            .outcome(outcome(completed(), log));
        let session = Arc::new(SlowSession::default());
        let (run, mut rx) = streamed(session.clone());
        tokio::join!(drive(async { Ok(&fake) }, run), async {
            loop {
                let event = rx.recv().await.expect("a terminal event arrives");
                if event.is_terminal() {
                    assert_eq!(session_log(session.as_ref()).await, FULL_SESSION);
                    break;
                }
            }
        });
    }

    #[tokio::test(start_paused = true)]
    async fn session_gets_the_outcome_when_the_sent_events_differ() {
        let log = full_log();
        let fake = Fake::new(400)
            .replies([polled(&[tool_call("other")])])
            .outcome(outcome(completed(), log.clone()));
        let (events, session) = delivered(&fake).await;
        assert_eq!(events.len(), log.len());
        assert_eq!(json(&events[1..]), json(&log[1..]));
        assert_eq!(session, FULL_SESSION);
    }

    #[tokio::test(start_paused = true)]
    async fn a_completed_run_collects_ok() {
        let fake = Fake::new(100).outcome(outcome(completed(), full_log()));
        let (result, _) = collected(&fake).await;
        let result = result.expect("the run is Ok");
        assert_eq!(result.events.len(), 5);
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_failure_collects_the_typed_error() {
        let failed = RunStatusPayload::AgentFailed(ErrorKindPayload::MaxTurnsExceeded(3));
        let log = vec![
            event(0),
            AgentEvent::RunFailed {
                error: AgentError::MaxTurnsExceeded(3).to_string(),
            },
        ];
        let fake = Fake::new(100).outcome(outcome(failed.clone(), log.clone()));
        let (events, _) = delivered(&fake).await;
        assert_eq!(json(&events), json(&log), "exactly one terminal event");

        let fake = Fake::new(100).outcome(outcome(failed, log));
        let (result, _) = collected(&fake).await;
        assert!(matches!(
            result,
            Err(RunError::Agent(AgentError::MaxTurnsExceeded(3)))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn an_interrupted_run_collects_the_canonical_text() {
        for (status, interrupt) in [
            (RunStatusPayload::Cancelled, RunInterrupt::Cancelled),
            (RunStatusPayload::TimedOut, RunInterrupt::TimedOut),
        ] {
            let fake = Fake::new(100).outcome(outcome(status, vec![event(0)]));
            let (result, _) = collected(&fake).await;
            match result {
                Err(RunError::Other(error)) => {
                    assert_eq!(error.to_string(), interrupt.terminal_message());
                }
                other => panic!(
                    "expected RunError::Other, got {:?}",
                    other.map(|r| r.events)
                ),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_interrupt_after_live_events_adds_one_terminal() {
        let log = vec![event(0), event(1)];
        let fake = Fake::new(400)
            .replies([polled(&log[..1])])
            .outcome(outcome(RunStatusPayload::Cancelled, log.clone()));
        let (events, _) = delivered(&fake).await;
        assert_eq!(fake.query_times(), [250]);
        let mut expected = log;
        expected.push(RunInterrupt::Cancelled.terminal_event());
        assert_eq!(json(&events), json(&expected));
    }

    #[tokio::test(start_paused = true)]
    async fn a_log_that_ends_in_run_completed_collects_ok() {
        let log = vec![event(0), run_completed()];
        let fake = Fake::new(100).outcome(outcome(RunStatusPayload::Cancelled, log));
        let (result, _) = collected(&fake).await;
        assert_eq!(result.expect("the log wins").events.len(), 2);
    }

    const INFRA: &str = "temporal workflow failed: boom";

    fn infra() -> RunError {
        RunError::Other(anyhow::anyhow!(INFRA))
    }

    fn ended() -> WaitFailure {
        WaitFailure::Ended(INFRA.to_owned())
    }

    #[tokio::test(start_paused = true)]
    async fn a_result_error_gives_one_run_failed() {
        let replies = [polled(&[tool_call("c1")])];
        let fake = Fake::new(400).replies(replies).outcome(Err(ended()));
        let (events, session) = delivered(&fake).await;
        assert_eq!(
            json(&events),
            json(&[
                tool_call("c1"),
                AgentEvent::RunFailed {
                    error: INFRA.to_owned()
                }
            ])
        );
        assert_eq!(session, ["user"]);

        let fake = Fake::new(400).outcome(Err(ended()));
        let (result, _) = collected(&fake).await;
        assert!(matches!(result, Err(RunError::Other(e)) if e.to_string() == INFRA));
    }

    #[tokio::test(start_paused = true)]
    async fn an_outage_does_not_change_the_stream_or_the_session() {
        let log = full_log();
        let fake = Fake::new(2000)
            .outage(400, 1)
            .replies([polled(&log[..2]), polled(&log[2..4])])
            .outcome(outcome(completed(), log.clone()));
        let (events, session) = delivered(&fake).await;
        assert_eq!(json(&events), json(&log));
        assert_eq!(session, FULL_SESSION);
    }

    /// Fail a test of an endless outage if the outage limit does not end the run.
    async fn ends_at_the_limit<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(60), future)
            .await
            .expect("the outage limit does not end the run")
    }

    #[tokio::test(start_paused = true)]
    async fn an_unknown_outcome_collects_the_typed_error() {
        let fake = Fake::new(10_000).outage(400, usize::MAX);
        let (result, session) = ends_at_the_limit(collected_with(&fake, policy(2))).await;
        let error = result.expect_err("the outcome is unknown");
        let unknown = RunOutcomeUnknown::from_run_error(&error).expect("the typed error");
        assert_eq!(unknown.reason(), OutcomeUnknownReason::LimitReached);
        assert_eq!(fake.elapsed(), 2400);
        assert_eq!(session, ["user"]);

        let fake = Fake::new(10_000).outage(400, usize::MAX);
        let (mut run, rx) = streamed(Arc::new(MemorySession::new()));
        run.outage = policy(2);
        ends_at_the_limit(drive(async { Ok(&fake) }, run)).await;
        let events = guarded_stream(rx).collect::<Vec<_>>().await;
        assert_eq!(
            json(&events),
            json(&[AgentEvent::RunFailed {
                error: error.to_string()
            }])
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_dropped_in_an_outage_still_writes_the_session() {
        // The outage is from 400 ms to 3400 ms.
        let fake = Fake::new(5000)
            .outage(400, 2)
            .outcome(outcome(completed(), full_log()));
        let session = Arc::new(MemorySession::new());
        let (run, rx) = streamed(session.clone());
        tokio::join!(drive(async { Ok(&fake) }, run), async move {
            sleep(Duration::from_secs(1)).await;
            drop(guarded_stream(rx));
        });
        assert_eq!(session_log(session.as_ref()).await, FULL_SESSION);
    }

    #[tokio::test]
    async fn start_failure_gives_one_run_failed() {
        let session = Arc::new(MemorySession::new());
        let (run, rx) = streamed(session.clone());
        drive(async { Err::<&Fake, _>(infra()) }, run).await;
        let events = guarded_stream(rx).collect::<Vec<_>>().await;
        assert_eq!(
            json(&events),
            json(&[AgentEvent::RunFailed {
                error: INFRA.to_owned()
            }])
        );
        assert_eq!(session_log(session.as_ref()).await, ["user"]);
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_before_the_start_cancels_the_started_run() {
        let fake = Fake::new(100);
        let (run, _rx) = streamed(Arc::new(MemorySession::new()));
        run.cancel.cancel();
        let start = async {
            sleep(Duration::from_millis(30)).await;
            Ok(&fake)
        };
        drive(start, run).await;
        assert_eq!(fake.cancel_times(), [30]);
    }

    #[tokio::test(start_paused = true)]
    async fn dropped_stream_still_writes_the_session() {
        let fake = Fake::new(400).outcome(outcome(completed(), full_log()));
        let session = Arc::new(MemorySession::new());
        let (run, rx) = streamed(session.clone());
        drop(guarded_stream(rx));
        drive(async { Ok(&fake) }, run).await;
        assert_eq!(session_log(session.as_ref()).await, FULL_SESSION);
        assert!(fake.query_times().is_empty());
        assert!(fake.cancel_times().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_dropped_after_a_live_event_still_writes_the_session() {
        let log = full_log();
        let fake = Fake::new(10_000)
            .replies([polled(&log[..1])])
            .outcome(outcome(completed(), log));
        let session = Arc::new(MemorySession::new());
        let (run, rx) = streamed(session.clone());
        tokio::join!(drive(async { Ok(&fake) }, run), async move {
            let first = guarded_stream(rx).next().await;
            assert!(matches!(first, Some(AgentEvent::ToolCallItem { .. })));
        });
        assert_eq!(session_log(session.as_ref()).await, FULL_SESSION);
        assert_eq!(fake.query_times(), [250]);
        assert!(fake.cancel_times().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn unread_stream_still_writes_the_session() {
        let log = full_log();
        let fake = Fake::new(400)
            .replies([polled(&log[..2])])
            .outcome(outcome(completed(), log));
        let session = Arc::new(MemorySession::new());
        let (run, _rx) = streamed(session.clone());
        // A spawn, as in the caller: the future of `drive` must be `Send`.
        let fake: &'static Fake = Box::leak(Box::new(fake));
        tokio::spawn(drive(async move { Ok(fake) }, run))
            .await
            .expect("the task ends");
        assert_eq!(session_log(session.as_ref()).await, FULL_SESSION);
    }

    /// The name of each released value, and whether the stream was still open.
    type Releases = Arc<Mutex<Vec<(&'static str, bool)>>>;

    /// Notes its drop. A drop flag does not depend on the schedule of the tasks.
    struct Probe {
        name: &'static str,
        stream: mpsc::WeakUnboundedSender<AgentEvent>,
        releases: Releases,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            let open = self.stream.upgrade().is_some();
            self.releases.lock().unwrap().push((self.name, open));
        }
    }

    struct ProbedSession {
        inner: MemorySession,
        append_panics: bool,
        _probe: Probe,
    }

    #[async_trait]
    impl Session for ProbedSession {
        async fn append(&self, events: &[SessionEvent]) -> Result<(), SessionError> {
            assert!(!self.append_panics, "scripted append panic");
            self.inner.append(events).await
        }

        async fn events(
            &self,
            since: Option<SequenceId>,
        ) -> Result<Vec<SessionEvent>, SessionError> {
            self.inner.events(since).await
        }

        async fn snapshot(&self) -> Result<ConversationSnapshot, SessionError> {
            self.inner.snapshot().await
        }
    }

    /// Drive one run to the end of its stream. The session and the context must
    /// be released before the stream ends: first the session, then the context.
    async fn assert_released_before_the_end(
        start_fails: bool,
        result: Result<DurableRunOutcome, WaitFailure>,
        append_panics: bool,
    ) -> Vec<AgentEvent> {
        let fake = Fake::new(100).outcome(result);
        let (tail, rx) = tail();
        let releases = Releases::default();
        let probe = |name| Probe {
            name,
            stream: tail.tx.downgrade(),
            releases: releases.clone(),
        };
        let session = Arc::new(ProbedSession {
            inner: MemorySession::new(),
            append_panics,
            _probe: probe("session"),
        });
        let released = Arc::downgrade(&session);
        let run = StreamedRun {
            context: probe("context"),
            session,
            recorder: Arc::new(Mutex::new(SessionRecorder::new("a"))),
            cancel: CancellationToken::new(),
            failure: FailureSlot::new(),
            run_error: RunErrorSlot::new(),
            outage: policy(300),
            tail,
        };
        let start = async {
            if start_fails {
                Err(infra())
            } else {
                Ok(&fake)
            }
        };
        let (driven, events) =
            tokio::join!(AssertUnwindSafe(drive(start, run)).catch_unwind(), async {
                let events = guarded_stream(rx).collect::<Vec<_>>().await;
                assert!(released.upgrade().is_none(), "the session is still held");
                events
            });
        assert_eq!(driven.is_err(), append_panics);
        assert_eq!(
            *releases.lock().unwrap(),
            [("session", true), ("context", true)],
            "each value and whether the stream was open at its release"
        );
        events
    }

    #[tokio::test(start_paused = true)]
    async fn a_completed_run_releases_before_the_end() {
        let log = full_log();
        let result = outcome(completed(), log.clone());
        let events = assert_released_before_the_end(false, result, false).await;
        assert_eq!(json(&events), json(&log));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_start_releases_before_the_end() {
        let result = outcome(completed(), Vec::new());
        assert_released_before_the_end(true, result, false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_wait_releases_before_the_end() {
        assert_released_before_the_end(false, Err(ended()), false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_panic_releases_before_the_end() {
        let result = outcome(completed(), full_log());
        let events = assert_released_before_the_end(false, result, true).await;
        assert_eq!(
            json(&events),
            json(&[AgentEvent::RunFailed {
                error: TASK_ENDED.to_owned()
            }])
        );
    }

    #[tokio::test]
    async fn closed_channel_without_terminal_fails_collect() {
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(event(0)).unwrap();
        drop(tx);
        match RunResultStreaming::new(guarded_stream(rx)).collect().await {
            Err(RunError::Other(error)) => assert_eq!(
                error.to_string(),
                "temporal run task ended before the run finished"
            ),
            other => panic!(
                "expected RunError::Other, got {:?}",
                other.map(|r| r.events)
            ),
        }
    }

    #[tokio::test]
    async fn guard_adds_nothing_after_a_terminal() {
        let (tx, rx) = mpsc::unbounded_channel();
        tx.send(run_completed()).unwrap();
        drop(tx);
        let mut stream = guarded_stream(rx);
        assert!(stream.next().await.is_some_and(|event| event.is_terminal()));
        assert!(stream.next().await.is_none());
        assert!(stream.next().await.is_none(), "a poll after the end");
    }
}
