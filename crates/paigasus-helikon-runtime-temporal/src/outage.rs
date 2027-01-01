//! The wait for the result of a run, with recovery after a server outage.
//!
//! An RPC error of the wait does not tell how the workflow ended. [`wait_result`]
//! then probes the server and waits again. Each outage has a time limit. A
//! transient blob-store failure of the claim check is handled the same way, with
//! its own time limit.

use std::time::Duration;

use paigasus_helikon_core::RunError;
use temporalio_client::errors::{WorkflowGetResultError, WorkflowInteractionError};
use temporalio_client::tonic::Code;
use tokio::time::Instant;

use crate::claim_check::error::has_transient_store_error;
use crate::error::{OutcomeUnknownReason, RunOutcomeUnknown};
use crate::live::WorkflowRun;
use crate::payloads::DurableRunOutcome;

/// The default time limit of one outage.
pub(crate) const DEFAULT_OUTAGE_LIMIT: Duration = Duration::from_secs(300);
/// The timeout of one probe, with the connect.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// The pause before the second probe of an outage. Each later pause is two
/// times longer.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
/// The longest pause between two probes.
const MAX_PAUSE: Duration = Duration::from_secs(10);
/// A wait of this length closes the outage.
const RECOVERED_AFTER: Duration = Duration::from_secs(10);
/// The time from the first `NotFound` until a `NotFound` ends the loop.
const NOT_FOUND_LIMIT: Duration = Duration::from_secs(30);
/// The number of outages in one run that gives a warning.
const MANY_OUTAGES: u32 = 5;

/// The ids of one workflow run.
#[derive(Debug, Clone)]
pub(crate) struct RunIds {
    pub(crate) workflow_id: String,
    pub(crate) run_id: Option<String>,
}

/// Why a wait or a probe failed, by what the loop does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WaitFailure {
    /// The workflow ended without an outcome. The text is the full error.
    Ended(String),
    /// The client cannot read the reply of the server.
    Unreadable(String),
    /// The server does not know the workflow.
    NotFound(String),
    /// A later try can succeed.
    Transient(String),
    /// The blob store of the claim check failed. A later try can succeed.
    Store(String),
}

impl WaitFailure {
    fn error(&self) -> &str {
        match self {
            Self::Ended(error)
            | Self::Unreadable(error)
            | Self::NotFound(error)
            | Self::Transient(error)
            | Self::Store(error) => error,
        }
    }
}

/// Sort an error of the wait for the result.
pub(crate) fn classify_result(err: &WorkflowGetResultError) -> WaitFailure {
    match err {
        _ if err.is_workflow_outcome() => {
            WaitFailure::Ended(format!("temporal workflow failed: {err}"))
        }
        WorkflowGetResultError::NotFound(_) => WaitFailure::NotFound(err.to_string()),
        WorkflowGetResultError::Rpc(status) => classify_code(status.code(), err.to_string()),
        // The claim-check codec of the client could not reach its blob store.
        WorkflowGetResultError::PayloadConversion(_) if has_transient_store_error(err) => {
            WaitFailure::Store(err.to_string())
        }
        // `WorkflowGetResultError` is `#[non_exhaustive]`.
        _ => WaitFailure::Unreadable(err.to_string()),
    }
}

/// Sort an error of a probe.
pub(crate) fn classify_probe(err: &WorkflowInteractionError) -> WaitFailure {
    match err {
        WorkflowInteractionError::NotFound(_) => WaitFailure::NotFound(err.to_string()),
        WorkflowInteractionError::Rpc(status) => classify_code(status.code(), err.to_string()),
        // `WorkflowInteractionError` is `#[non_exhaustive]`.
        _ => WaitFailure::Unreadable(err.to_string()),
    }
}

/// Refusals such as `PermissionDenied` are transient too. A proxy without a
/// backend and an expired token give the same codes.
fn classify_code(code: Code, error: String) -> WaitFailure {
    match code {
        Code::NotFound => WaitFailure::NotFound(error),
        _ => WaitFailure::Transient(error),
    }
}

/// `true` for a failure that the log reports as a problem with the Temporal
/// server. A blob store failure is not one.
fn counts_as_server_outage(failure: &WaitFailure) -> bool {
    !matches!(failure, WaitFailure::Store(_))
}

/// How one run handles its outages.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OutagePolicy {
    /// The time limit of each outage. Zero turns the recovery off.
    pub(crate) limit: Duration,
    /// Each pause is multiplied by this value.
    pub(crate) pause_factor: f64,
}

impl OutagePolicy {
    /// The pause factor is random, from 0.8 to 1.2. Many runs thus do not probe
    /// the server at the same moment.
    pub(crate) fn new(limit: Duration) -> Self {
        let [a, b, ..] = *uuid::Uuid::new_v4().as_bytes();
        let unit = f64::from(u16::from_be_bytes([a, b])) / 65_536.0;
        Self {
            limit,
            pause_factor: 0.8 + 0.4 * unit,
        }
    }
}

/// The state of one outage.
struct Outage {
    started: Instant,
    /// The pause before the next probe. Zero before the first probe.
    pause: Duration,
    /// The first `NotFound` after the last transient error.
    not_found_since: Option<Instant>,
    failures: u32,
    /// This outage is in the number of server outages of the run.
    counted: bool,
    /// The log has the line for the first successful probe after the warning.
    answer_logged: bool,
}

impl Outage {
    fn start() -> Self {
        Self {
            started: Instant::now(),
            pause: Duration::ZERO,
            not_found_since: None,
            failures: 0,
            counted: false,
            answer_logged: false,
        }
    }

    /// Count and log a failed wait or a failed probe.
    fn note_failure(&mut self, ids: &RunIds, error: &str) {
        self.failures += 1;
        let RunIds {
            workflow_id,
            run_id,
        } = ids;
        // A short connection loss is usual. Only the second failure gives a warning.
        if self.failures == 2 {
            tracing::warn!(
                target: "paigasus::runtime_temporal::live",
                %workflow_id,
                run_id = run_id.as_deref(),
                %error,
                "the wait for the temporal run failed again; the runner tries again"
            );
        } else {
            tracing::debug!(
                target: "paigasus::runtime_temporal::live",
                %workflow_id,
                run_id = run_id.as_deref(),
                %error,
                "the wait for the temporal run failed"
            );
        }
    }

    /// Log the first successful probe after the warning.
    fn note_answer(&mut self, ids: &RunIds) {
        if self.failures >= 2 && !self.answer_logged {
            self.answer_logged = true;
            tracing::info!(
                target: "paigasus::runtime_temporal::live",
                workflow_id = %ids.workflow_id,
                run_id = ids.run_id.as_deref(),
                "the temporal server answers again; the wait continues"
            );
        }
    }

    fn next_pause(&mut self) -> Duration {
        let pause = self.pause;
        self.pause = (pause * 2).clamp(FIRST_PAUSE, MAX_PAUSE);
        pause
    }
}

/// Wait for the outcome of `run`, also after server outages.
///
/// A failed wait opens an outage. The loop then probes the server until a probe
/// succeeds, and waits again. A successful probe does not close the outage,
/// because the server can still refuse each wait. A wait of [`RECOVERED_AFTER`]
/// or more closes it.
///
/// A failing blob store has its own clock, because a wait that fails slowly
/// closes each outage. The clock starts at the first store failure, and a failed
/// wait of another kind clears it. It also ends the wait at the outage limit.
///
/// The error is a [`RunOutcomeUnknown`], or the text of an ended workflow.
pub(crate) async fn wait_result<R: WorkflowRun + ?Sized>(
    run: &R,
    policy: OutagePolicy,
) -> Result<DurableRunOutcome, RunError> {
    let ids = run.ids();
    if policy.limit.is_zero() {
        return run
            .result(true)
            .await
            .map_err(|failure| final_error(&ids, failure));
    }

    let mut outage: Option<Outage> = None;
    let mut outages = 0;
    let mut store_failing_since: Option<Instant> = None;
    loop {
        let wait_started = Instant::now();
        let failure = match run.result(false).await {
            Ok(outcome) => return Ok(outcome),
            Err(failure @ (WaitFailure::Ended(_) | WaitFailure::Unreadable(_))) => {
                return Err(final_error(&ids, failure));
            }
            Err(failure) => failure,
        };
        if matches!(failure, WaitFailure::Store(_)) {
            let since = store_failing_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= policy.limit {
                return Err(limit_reached(&ids, &failure));
            }
        } else {
            store_failing_since = None;
        }
        if wait_started.elapsed() >= RECOVERED_AFTER {
            outage = None;
        }
        let outage = outage.get_or_insert_with(Outage::start);
        if counts_as_server_outage(&failure) && !outage.counted {
            outage.counted = true;
            outages += 1;
            if outages == MANY_OUTAGES {
                tracing::warn!(
                    target: "paigasus::runtime_temporal::live",
                    workflow_id = %ids.workflow_id,
                    run_id = ids.run_id.as_deref(),
                    error = failure.error(),
                    outages,
                    "the connection to the temporal server is not stable"
                );
            }
        }
        recover(run, &ids, policy, outage, failure).await?;
    }
}

/// Probe the server until a probe succeeds. An `Err` ends the wait.
async fn recover<R: WorkflowRun + ?Sized>(
    run: &R,
    ids: &RunIds,
    policy: OutagePolicy,
    outage: &mut Outage,
    mut failure: WaitFailure,
) -> Result<(), RunError> {
    // After a store failure, a good probe does not tell that the server was away.
    let server_started = counts_as_server_outage(&failure);
    loop {
        match failure {
            WaitFailure::Ended(_) | WaitFailure::Unreadable(_) => {
                return Err(final_error(ids, failure));
            }
            WaitFailure::NotFound(_) => {
                outage.not_found_since.get_or_insert_with(Instant::now);
            }
            WaitFailure::Transient(_) | WaitFailure::Store(_) => outage.not_found_since = None,
        }
        outage.note_failure(ids, failure.error());
        if outage
            .not_found_since
            .is_some_and(|since| since.elapsed() >= NOT_FOUND_LIMIT)
        {
            return Err(final_error(ids, failure));
        }

        // Do not add the limit to an `Instant`. A large limit overflows it.
        let left = policy.limit.saturating_sub(outage.started.elapsed());
        if left.is_zero() {
            return Err(limit_reached(ids, &failure));
        }
        let pause = outage.next_pause().mul_f64(policy.pause_factor);
        let probe = async {
            if !pause.is_zero() {
                tokio::time::sleep(pause).await;
            }
            tokio::time::timeout(PROBE_TIMEOUT, run.probe())
                .await
                .unwrap_or_else(|_| {
                    let error = "the probe of the temporal server timed out";
                    Err(WaitFailure::Transient(error.to_owned()))
                })
        };
        match tokio::time::timeout(left, probe).await {
            Err(_) => return Err(limit_reached(ids, &failure)),
            Ok(Ok(())) => {
                if server_started {
                    outage.note_answer(ids);
                }
                return Ok(());
            }
            Ok(Err(next)) => failure = next,
        }
    }
}

/// The error of a run whose wait ends with `failure`.
fn final_error(ids: &RunIds, failure: WaitFailure) -> RunError {
    let (reason, error) = match failure {
        WaitFailure::Ended(error) => return RunError::Other(anyhow::anyhow!(error)),
        WaitFailure::Unreadable(error) => (OutcomeUnknownReason::Unreadable, error),
        WaitFailure::NotFound(error) => (OutcomeUnknownReason::NotFound, error),
        WaitFailure::Transient(error) | WaitFailure::Store(error) => {
            (OutcomeUnknownReason::LimitReached, error)
        }
    };
    unknown(ids, reason, error)
}

fn limit_reached(ids: &RunIds, failure: &WaitFailure) -> RunError {
    let error = failure.error().to_owned();
    unknown(ids, OutcomeUnknownReason::LimitReached, error)
}

/// Make and log a [`RunOutcomeUnknown`]. A dropped stream has no reader of the
/// error, so the log must have it.
fn unknown(ids: &RunIds, reason: OutcomeUnknownReason, error: String) -> RunError {
    tracing::warn!(
        target: "paigasus::runtime_temporal::live",
        workflow_id = %ids.workflow_id,
        run_id = ids.run_id.as_deref(),
        ?reason,
        %error,
        "the wait for the temporal run ends; the outcome is unknown"
    );
    RunError::Other(anyhow::Error::new(RunOutcomeUnknown::new(
        ids.clone(),
        reason,
        error,
    )))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use paigasus_helikon_core::TokenUsage;
    use temporalio_client::tonic::Status;
    use temporalio_common::data_converters::PayloadConversionError;
    use temporalio_common::error::{ApplicationFailure, IncomingError};

    use super::*;
    use crate::claim_check::error::{Cause, ClaimCheckError, Operation};
    use crate::live::{CancelFailure, QueryFailure};
    use crate::payloads::{LiveEventsPage, RunStatusPayload};

    /// The delay of a wait or a probe, and then its result.
    type Step = (Duration, Result<(), WaitFailure>);

    /// More probes than this show a loop with no pause. Paused time does not
    /// advance in such a loop, so an outer timeout cannot stop it.
    const PROBE_MAX: usize = 1000;

    fn ok() -> Step {
        (Duration::ZERO, Ok(()))
    }

    fn transient() -> Step {
        let failure = WaitFailure::Transient("unavailable".to_owned());
        (Duration::ZERO, Err(failure))
    }

    fn not_found() -> Step {
        let failure = WaitFailure::NotFound("no workflow".to_owned());
        (Duration::ZERO, Err(failure))
    }

    fn unreadable() -> Step {
        let failure = WaitFailure::Unreadable("bad payload".to_owned());
        (Duration::ZERO, Err(failure))
    }

    fn store() -> Step {
        let failure = WaitFailure::Store("claim check get failed".to_owned());
        (Duration::ZERO, Err(failure))
    }

    const ENDED: &str = "temporal workflow failed: Workflow terminated";

    fn ended() -> Step {
        (Duration::ZERO, Err(WaitFailure::Ended(ENDED.to_owned())))
    }

    fn after(seconds: f64, (_, result): Step) -> Step {
        (Duration::from_secs_f64(seconds), result)
    }

    fn hang() -> Step {
        (Duration::MAX, Ok(()))
    }

    /// A scripted run. The first wait of most tests fails at once, so the times
    /// are milliseconds from the first failure.
    struct Script {
        start: Instant,
        /// The first waits. Each later wait gets `last_wait`.
        waits: Mutex<VecDeque<Step>>,
        last_wait: Step,
        /// The first probes. Each later probe gets `last_probe`.
        probes: Mutex<VecDeque<Step>>,
        last_probe: Step,
        probe_times: Mutex<Vec<u128>>,
        /// The `sdk_retries` value of each wait.
        sdk_retries: Mutex<Vec<bool>>,
    }

    impl Script {
        /// The probes succeed at once.
        fn new(waits: impl IntoIterator<Item = Step>, last_wait: Step) -> Self {
            Self {
                start: Instant::now(),
                waits: Mutex::new(waits.into_iter().collect()),
                last_wait,
                probes: Mutex::default(),
                last_probe: ok(),
                probe_times: Mutex::default(),
                sdk_retries: Mutex::default(),
            }
        }

        fn probes(mut self, probes: impl IntoIterator<Item = Step>, last_probe: Step) -> Self {
            self.probes = Mutex::new(probes.into_iter().collect());
            self.last_probe = last_probe;
            self
        }

        fn elapsed(&self) -> u128 {
            self.start.elapsed().as_millis()
        }

        fn probe_times(&self) -> Vec<u128> {
            self.probe_times.lock().unwrap().clone()
        }

        fn sdk_retries(&self) -> Vec<bool> {
            self.sdk_retries.lock().unwrap().clone()
        }

        async fn wait(&self, limit: Duration) -> Result<(), RunError> {
            self.wait_with(OutagePolicy {
                limit,
                pause_factor: 1.0,
            })
            .await
        }

        /// The outer timeout ends an endless loop.
        async fn wait_with(&self, policy: OutagePolicy) -> Result<(), RunError> {
            tokio::time::timeout(Duration::from_secs(3600), wait_result(self, policy))
                .await
                .expect("the loop ends")
                .map(drop)
        }
    }

    async fn play((delay, result): Step) -> Result<(), WaitFailure> {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        result
    }

    #[async_trait]
    impl WorkflowRun for Script {
        async fn result(&self, sdk_retries: bool) -> Result<DurableRunOutcome, WaitFailure> {
            self.sdk_retries.lock().unwrap().push(sdk_retries);
            let step = self.waits.lock().unwrap().pop_front();
            play(step.unwrap_or_else(|| self.last_wait.clone())).await?;
            Ok(DurableRunOutcome {
                status: RunStatusPayload::Cancelled,
                events: Vec::new(),
                usage: TokenUsage::default(),
            })
        }

        async fn probe(&self) -> Result<(), WaitFailure> {
            {
                let mut times = self.probe_times.lock().unwrap();
                times.push(self.elapsed());
                assert!(times.len() < PROBE_MAX, "the loop has no pause");
            }
            let step = self.probes.lock().unwrap().pop_front();
            play(step.unwrap_or_else(|| self.last_probe.clone())).await
        }

        fn ids(&self) -> RunIds {
            RunIds {
                workflow_id: "w".to_owned(),
                run_id: Some("r".to_owned()),
            }
        }

        async fn cancel(&self, _request_id: &str) -> Result<(), CancelFailure> {
            unreachable!("the wait sends no cancel request")
        }

        async fn live_events(&self, _offset: u64) -> Result<LiveEventsPage, QueryFailure> {
            unreachable!("the wait sends no query")
        }
    }

    const MINUTES_5: Duration = Duration::from_secs(300);

    /// The reason of an unknown outcome. Its ids must be the ids of the run.
    fn reason(result: Result<(), RunError>) -> OutcomeUnknownReason {
        let error = result.expect_err("the outcome is unknown");
        let unknown = RunOutcomeUnknown::from_run_error(&error).expect("the typed error");
        assert_eq!(unknown.workflow_id(), "w");
        assert_eq!(unknown.run_id(), Some("r"));
        unknown.reason()
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_outage_recovers() {
        let run =
            Script::new([transient()], ok()).probes([transient(), transient(), transient()], ok());
        run.wait(MINUTES_5).await.expect("the run is Ok");
        assert_eq!(run.probe_times(), [0, 1000, 3000, 7000]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_outcome_during_the_outage_arrives_at_once() {
        let run = Script::new([transient()], ok());
        run.wait(MINUTES_5).await.expect("the run is Ok");
        assert_eq!(run.elapsed(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_end_during_the_outage_keeps_its_error() {
        let run = Script::new([transient()], ended());
        let error = run.wait(MINUTES_5).await.expect_err("the workflow ended");
        assert_eq!(error.to_string(), ENDED);
        assert!(RunOutcomeUnknown::from_run_error(&error).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn each_outage_has_its_own_limit() {
        // Each first probe hangs for 5 s, and the others fail. The successful
        // probe is at 200 s: 0, 6, 8, 12, 20, 30, ... 200.
        let outage = || {
            let failures = std::iter::repeat_with(transient).take(21);
            std::iter::once(hang()).chain(failures).chain([ok()])
        };
        let run = Script::new([transient(), after(60.0, transient())], ok())
            .probes(outage().chain(outage()), ok());
        run.wait(MINUTES_5).await.expect("the run is Ok");
        assert_eq!(run.elapsed(), 460_000);
    }

    #[tokio::test(start_paused = true)]
    async fn the_limit_ends_a_pause() {
        let run = Script::new([], transient()).probes([], transient());
        let result = run.wait(Duration::from_secs(20)).await;
        assert_eq!(reason(result), OutcomeUnknownReason::LimitReached);
        assert_eq!(run.elapsed(), 20_000);
        assert_eq!(run.probe_times(), [0, 1000, 3000, 7000, 15_000]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_limit_ends_a_probe_that_hangs() {
        let run = Script::new([], transient()).probes([], hang());
        let result = run.wait(Duration::from_secs(2)).await;
        assert_eq!(reason(result), OutcomeUnknownReason::LimitReached);
        assert_eq!(run.elapsed(), 2000);
    }

    #[tokio::test(start_paused = true)]
    async fn refused_waits_after_good_probes_reach_the_limit() {
        let run = Script::new([], transient());
        let result = run.wait(MINUTES_5).await;
        assert_eq!(reason(result), OutcomeUnknownReason::LimitReached);
        assert_eq!(run.elapsed(), 300_000);
        assert_eq!(run.probe_times().len(), 33);

        let run = Script::new([transient()], after(9.9, transient()));
        let result = run.wait(MINUTES_5).await;
        assert_eq!(reason(result), OutcomeUnknownReason::LimitReached);
        assert!((300_000..=310_000).contains(&run.elapsed()));
        assert!(run.probe_times().len() <= 17);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_of_ten_seconds_closes_the_outage() {
        let waits = std::iter::repeat_with(|| after(10.0, transient())).take(40);
        let run = Script::new(waits, ok());
        run.wait(MINUTES_5).await.expect("the run is Ok");
        assert_eq!(run.elapsed(), 400_000);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_store_failures_reach_the_limit() {
        // Each wait is long enough to close the outage.
        let run = Script::new([], after(12.0, store()));
        let limit = Duration::from_secs(60);
        let result = tokio::time::timeout(Duration::from_secs(600), run.wait(limit))
            .await
            .expect("the limit ends the wait");
        assert_eq!(reason(result), OutcomeUnknownReason::LimitReached);
        assert!((60_000..90_000).contains(&run.elapsed()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_store_failure_recovers() {
        let run = Script::new([store(), store()], ok());
        run.wait(MINUTES_5).await.expect("the run is Ok");
    }

    #[tokio::test(start_paused = true)]
    async fn another_failure_clears_the_store_clock() {
        // The store waits end at 12 s and 94 s, so a clock that the transient
        // error does not clear is above the limit at the second one.
        let waits = [
            after(12.0, store()),
            after(70.0, transient()),
            after(12.0, store()),
        ];
        let run = Script::new(waits, ok());
        run.wait(Duration::from_secs(60))
            .await
            .expect("the run is Ok");
        assert_eq!(run.elapsed(), 94_000);
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_wait_before_a_store_failure_does_not_count() {
        let run = Script::new([after(1000.0, store())], ok());
        run.wait(Duration::from_secs(60))
            .await
            .expect("the run is Ok");
    }

    #[tokio::test(start_paused = true)]
    async fn the_limit_does_not_stop_a_wait() {
        let run = Script::new([transient()], after(100.0, ok()))
            .probes([transient(), transient()], after(1.0, ok()));
        run.wait(Duration::from_secs(5))
            .await
            .expect("the run is Ok");
        assert_eq!(run.elapsed(), 104_000);
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_not_found_recovers() {
        let run = Script::new([transient()], ok()).probes([not_found(), not_found()], ok());
        run.wait(MINUTES_5).await.expect("the run is Ok");
        assert_eq!(run.probe_times(), [0, 1000, 3000]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_probe_hangs() {
        let run = Script::new([transient()], ok()).probes([hang()], ok());
        run.wait(MINUTES_5).await.expect("the run is Ok");
        assert_eq!(run.probe_times(), [0, 6000]);
    }

    #[tokio::test(start_paused = true)]
    async fn not_found_ends_after_thirty_seconds() {
        let run = Script::new([], not_found()).probes([], not_found());
        let result = run.wait(MINUTES_5).await;
        assert_eq!(reason(result), OutcomeUnknownReason::NotFound);
        assert_eq!(run.elapsed(), 35_000);
        assert_eq!(
            run.probe_times(),
            [0, 1000, 3000, 7000, 15_000, 25_000, 35_000]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_good_probe_does_not_clear_the_not_found_time() {
        let run = Script::new([], not_found());
        let result = run.wait(MINUTES_5).await;
        assert_eq!(reason(result), OutcomeUnknownReason::NotFound);
        assert_eq!(run.elapsed(), 35_000);
    }

    #[tokio::test(start_paused = true)]
    async fn a_transient_error_clears_the_not_found_time() {
        // `NotFound` at 0, 1, 3, 7, 15 and 25 s, `Transient` at 35 s.
        let probes = std::iter::repeat_with(not_found)
            .take(6)
            .chain([transient(), not_found()]);
        let run = Script::new([transient()], ok()).probes(probes, ok());
        run.wait(MINUTES_5).await.expect("the run is Ok");
        assert_eq!(run.elapsed(), 55_000);
    }

    #[tokio::test(start_paused = true)]
    async fn the_pause_factor_changes_the_pauses() {
        let run = Script::new([], transient()).probes([], transient());
        let policy = OutagePolicy {
            limit: Duration::from_secs(5),
            pause_factor: 1.2,
        };
        let result = run.wait_with(policy).await;
        assert_eq!(reason(result), OutcomeUnknownReason::LimitReached);
        assert_eq!(run.probe_times(), [0, 1200, 3600]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreadable_result_ends_at_once() {
        let run = Script::new([], unreadable());
        let result = run.wait(MINUTES_5).await;
        assert_eq!(reason(result), OutcomeUnknownReason::Unreadable);
        assert!(run.probe_times().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreadable_probe_ends_at_once() {
        let run = Script::new([], transient()).probes([], unreadable());
        let result = run.wait(MINUTES_5).await;
        assert_eq!(reason(result), OutcomeUnknownReason::Unreadable);
        assert_eq!(run.probe_times(), [0]);
    }

    #[tokio::test(start_paused = true)]
    async fn zero_limit_waits_one_time() {
        for (step, expected) in [
            (transient(), Some(OutcomeUnknownReason::LimitReached)),
            (not_found(), Some(OutcomeUnknownReason::NotFound)),
            (unreadable(), Some(OutcomeUnknownReason::Unreadable)),
            (ended(), None),
            (store(), Some(OutcomeUnknownReason::LimitReached)),
        ] {
            let run = Script::new([], step);
            let result = run.wait(Duration::ZERO).await;
            match expected {
                Some(expected) => assert_eq!(reason(result), expected),
                None => assert_eq!(result.unwrap_err().to_string(), ENDED),
            }
            assert!(run.probe_times().is_empty());
            assert_eq!(run.sdk_retries(), [true]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_largest_limit_does_not_panic() {
        let run = Script::new([transient()], ok()).probes([transient()], ok());
        run.wait(Duration::MAX).await.expect("the run is Ok");
        assert_eq!(run.sdk_retries(), [false, false]);
    }

    #[test]
    fn a_transient_store_error_of_the_result_is_a_store_failure() {
        let sort = |error| classify_result(&WorkflowGetResultError::PayloadConversion(error));
        let wrap = |cause| {
            let error = ClaimCheckError::new(Operation::Get, None, cause);
            PayloadConversionError::EncodingError(Box::new(error))
        };

        assert!(matches!(sort(wrap(Cause::Timeout)), WaitFailure::Store(_)));
        assert!(matches!(
            sort(wrap(Cause::Missing)),
            WaitFailure::Unreadable(_)
        ));
        assert!(matches!(
            sort(PayloadConversionError::WrongEncoding),
            WaitFailure::Unreadable(_)
        ));
    }

    #[test]
    fn a_store_failure_is_not_a_server_outage() {
        let text = || "m".to_owned();
        assert!(!counts_as_server_outage(&WaitFailure::Store(text())));
        for failure in [
            WaitFailure::Ended(text()),
            WaitFailure::Unreadable(text()),
            WaitFailure::NotFound(text()),
            WaitFailure::Transient(text()),
        ] {
            assert!(counts_as_server_outage(&failure), "{failure:?}");
        }
    }

    #[test]
    fn classify_maps_each_error() {
        use WorkflowGetResultError as E;

        let boom = ApplicationFailure::new(anyhow::anyhow!("boom"));
        for error in [
            E::Failed(Box::new(IncomingError::Application(boom))),
            E::TimedOut,
            E::ContinuedAsNew,
        ] {
            let expected = format!("temporal workflow failed: {error}");
            assert_eq!(classify_result(&error), WaitFailure::Ended(expected));
        }
        for error in [
            E::PayloadConversion(PayloadConversionError::WrongEncoding),
            E::Other("m".into()),
        ] {
            let failure = classify_result(&error);
            assert!(matches!(failure, WaitFailure::Unreadable(_)), "{error:?}");
        }
        for error in [
            WorkflowInteractionError::PayloadConversion(PayloadConversionError::WrongEncoding),
            WorkflowInteractionError::Other("m".into()),
        ] {
            let failure = classify_probe(&error);
            assert!(matches!(failure, WaitFailure::Unreadable(_)), "{error:?}");
        }

        let not_found = Status::not_found("m");
        for failure in [
            classify_result(&E::NotFound(not_found.clone())),
            classify_result(&E::Rpc(not_found.clone())),
            classify_probe(&WorkflowInteractionError::NotFound(not_found.clone())),
            classify_probe(&WorkflowInteractionError::Rpc(not_found)),
        ] {
            assert!(matches!(failure, WaitFailure::NotFound(_)), "{failure:?}");
        }

        for code in [
            Code::AlreadyExists,
            Code::PermissionDenied,
            Code::Unimplemented,
            Code::InvalidArgument,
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
            let status = Status::new(code, "m");
            for failure in [
                classify_result(&E::Rpc(status.clone())),
                classify_probe(&WorkflowInteractionError::Rpc(status)),
            ] {
                assert!(matches!(failure, WaitFailure::Transient(_)), "{code:?}");
            }
        }
    }

    #[test]
    fn new_policies_have_a_factor_in_range() {
        let factors: Vec<f64> = (0..100)
            .map(|_| OutagePolicy::new(MINUTES_5).pause_factor)
            .collect();
        assert!(factors.iter().all(|factor| (0.8..=1.2).contains(factor)));
        assert!(factors.iter().any(|factor| *factor != factors[0]));
    }
}
