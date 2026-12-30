//! Cross-provider conformance suite for the `Model::invoke` stream
//! event-ordering contract.
//!
//! This internal (never-published) crate hosts a provider-agnostic checker and
//! a paced HTTP server. Each subject in `tests/conformance.rs` serves its own
//! captured wire bytes through that server and hands back the stream from its
//! real `Model::invoke`, so the suite exercises the production driver and the
//! production translator together — not a reimplementation of either.
//!
//! See `docs/superpowers/specs/2026-08-19-sma-533-stream-conformance-design.md`.
//! The SMA-567 design,
//! `docs/superpowers/specs/2026-11-22-sma-567-stream-conformance-extensions-design.md`,
//! records assertions 9 and 10, the added floors and the `UNCAPTURED` table.
//! The SMA-895 design,
//! `docs/superpowers/specs/2026-12-05-sma-895-error-after-terminal-event-scenario-design.md`,
//! records the `ErrorAfterTerminalEvent` scenario and the
//! `END_OF_BODY_TERMINATION` table.
//! The SMA-898 design,
//! `docs/superpowers/specs/2026-12-28-sma-898-cut-after-last-data-chunk-design.md`,
//! records the `ErrorBeforeEndSentinel` scenario.
//! The SMA-900 design,
//! `docs/superpowers/specs/2026-12-17-sma-900-cancel-on-item-design.md`,
//! records the `CancelOnItem` scenario, its control run and the `KNOWN_GAPS`
//! table.
//! The SMA-958 design,
//! `docs/superpowers/specs/2026-12-17-sma-958-cancel-on-item-captures-design.md`,
//! records the probes that serve or decline `CancelOnItem` for `anthropic`,
//! `openai/chat` and `litellm`.
//! The SMA-961 design,
//! `docs/superpowers/specs/2026-12-18-sma-961-litellm-batch-capture-design.md`,
//! records the capture that serves `CancelOnItem`, `ReasoningCleanStop` and
//! `ParallelToolCallCleanStop` for `litellm`.
//! The SMA-859 design,
//! `docs/superpowers/specs/2026-12-28-sma-859-parallel-tool-call-captures-design.md`,
//! records the captures that serve `ParallelToolCallCleanStop` for
//! `anthropic`, `bedrock`, `openai/chat` and `openai/responses`, and
//! `ToolCallCleanStop` for `anthropic` and `openai/chat`.
//! The SMA-858 design,
//! `docs/superpowers/specs/2026-12-30-sma-858-reasoning-captures-design.md`,
//! records the captures that serve `ReasoningCleanStop` for `bedrock` and
//! `openai/responses`.
//! The SMA-1139 design,
//! `docs/superpowers/specs/2026-12-30-sma-1139-bedrock-thinking-tool-call-design.md`,
//! records the capture that serves `ThinkingToolCallCleanStop` for `bedrock`.
#![forbid(unsafe_code)]

mod check;
mod declines;
pub mod eventstream;
#[cfg(test)]
mod fakes;
mod server;

pub use check::classify;
pub use declines::{KnownViolation, DECLINED, END_OF_BODY_TERMINATION, KNOWN_GAPS, UNCAPTURED};
pub use server::{Ending, PacedServer, Script};

use std::time::Duration;

use futures_util::stream::{BoxStream, StreamExt};
use paigasus_helikon_core::{CancellationToken, FinishReason, ModelError, ModelEvent};

/// One wire script, run against every subject that can express it.
///
/// The `a`/`b` pairs differ only in whether the script lets the translator
/// observe a stop reason before the stream ends. That distinction is the whole
/// point: with no stop reason buffered there is nothing for a broken driver to
/// wrongly flush, so the `a` variants cannot fail assertions 5 and 6 on their
/// own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scenario {
    /// Deltas, stop reason, usage, terminator, clean EOF.
    CleanStop,
    /// Stop reason observed, then the body ends cleanly with no terminator.
    TruncatedAfterStopReason,
    /// Body ends cleanly mid-generation; no stop reason is ever observed.
    TruncatedMidGeneration,
    /// Body aborted mid-generation; no stop reason is ever observed.
    ErrorMidGeneration,
    /// Stop reason observed, then the body is aborted.
    ErrorAfterStopReason,
    /// A complete turn through the terminal event of the wire, then the body is
    /// aborted. A wire with no terminal event sends the turn through the chunk
    /// that completes it.
    ErrorAfterTerminalEvent,
    /// A complete turn through the last data chunk, then the body is aborted
    /// before the end sentinel (`[DONE]`).
    ErrorBeforeEndSentinel,
    /// Cancelled mid-generation; no stop reason is ever observed.
    CancelMidGeneration,
    /// Stop reason observed, then cancelled before end-of-stream.
    CancelAfterStopReason,
    /// Cancelled when the consumer receives the subject's trigger item
    /// ([`StreamUnderTest::cancel_trigger`]). The trigger has a follower from
    /// the same upstream event, and no item may come after the trigger.
    CancelOnItem,
    /// A tool call whose name arrives split across two or more deltas.
    FragmentedToolName,
    /// One complete tool call followed by a tool-use stop reason.
    ToolCallCleanStop,
    /// A signed reasoning block, then optional text, then one complete tool call,
    /// then a tool-use stop reason. The translator must send a `ProviderData` that
    /// is scoped to the call. The floor checks that event. It does not check that
    /// the script has a signed block: each subject shows that for its own script.
    ThinkingToolCallCleanStop,
    /// Reasoning, then optional text, then one or more complete tool calls,
    /// then a stop reason. The stop reason can be a natural stop.
    /// `fixture_channel_order` declares the runs. Provider-neutral: any
    /// reasoning channel serves it.
    ReasoningCleanStop,
    /// Two or more complete tool calls, then a stop reason. The stop reason
    /// can be a natural stop. In each served capture the calls come one after
    /// the other, or whole in one chunk. No served capture has interleaved
    /// arguments. The SMA-859 design, §4, records the probes.
    ParallelToolCallCleanStop,
    /// One complete tool call with empty arguments (blank or `{}`), then a
    /// tool-use stop reason.
    ZeroArgToolCallCleanStop,
}

impl Scenario {
    /// Every scenario, in table order.
    pub const ALL: &'static [Scenario] = &[
        Scenario::CleanStop,
        Scenario::TruncatedAfterStopReason,
        Scenario::TruncatedMidGeneration,
        Scenario::ErrorMidGeneration,
        Scenario::ErrorAfterStopReason,
        Scenario::ErrorAfterTerminalEvent,
        Scenario::ErrorBeforeEndSentinel,
        Scenario::CancelMidGeneration,
        Scenario::CancelAfterStopReason,
        Scenario::CancelOnItem,
        Scenario::FragmentedToolName,
        Scenario::ToolCallCleanStop,
        Scenario::ThinkingToolCallCleanStop,
        Scenario::ReasoningCleanStop,
        Scenario::ParallelToolCallCleanStop,
        Scenario::ZeroArgToolCallCleanStop,
    ];

    /// Whether this scenario's script must let the translator observe a stop
    /// reason. Cross-checked against each subject's own declaration so a
    /// mis-transcribed fixture cannot make assertion 3 pass vacuously.
    ///
    /// `CancelOnItem` is `true`: each served wire is a complete turn that
    /// encodes a stop reason. The run is cancelled, so the value does not
    /// change the classification.
    pub fn expects_stop_reason(self) -> bool {
        matches!(
            self,
            Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::ErrorAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel
                | Scenario::CancelAfterStopReason
                | Scenario::CancelOnItem
                | Scenario::ToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ReasoningCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ZeroArgToolCallCleanStop
        )
    }
}

/// The item on whose receipt `CancelOnItem` fires the token.
///
/// The trigger matches the FIRST item of its kind in the stream. A subject must
/// choose a trigger whose first match is the item it means. Anthropic shows
/// the trap: its first `Usage` comes from `message_start`, not from a batch.
/// Add a variant only when a subject needs it. Anthropic uses
/// `FirstNonBlankToken`, because its synthesized-output stream first gives a
/// blank `TokenDelta("")`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelTrigger {
    /// The first `ModelEvent::Usage`.
    FirstUsage,
    /// The first `ModelEvent::ToolCallDelta` whose `name` is `Some`.
    FirstNamedToolCall,
    /// The first `ModelEvent::TokenDelta` whose text is not empty after trimming
    /// whitespace.
    FirstNonBlankToken,
}

impl CancelTrigger {
    /// Whether `event` is an item of this trigger's kind.
    pub fn matches(self, event: &ModelEvent) -> bool {
        match self {
            CancelTrigger::FirstUsage => matches!(event, ModelEvent::Usage { .. }),
            CancelTrigger::FirstNamedToolCall => {
                matches!(event, ModelEvent::ToolCallDelta { name: Some(_), .. })
            }
            CancelTrigger::FirstNonBlankToken => {
                matches!(event, ModelEvent::TokenDelta { text } if !text.trim().is_empty())
            }
        }
    }
}

/// One run of same-channel events, in wire order.
///
/// `ReasoningDelta`, `TokenDelta` and `ToolCallDelta` each map to one channel.
/// Adjacent events of one channel merge into one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// `ReasoningDelta` events.
    Reasoning,
    /// `TokenDelta` events.
    Text,
    /// `ToolCallDelta` events.
    Tool,
}

/// A tool call that a fixture carries: its name and its complete arguments as
/// JSON text.
///
/// `args` is text, not a parsed value, so that a table of calls can be a
/// `const`. The floor parses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpectedCall {
    /// The tool name of the call.
    pub name: &'static str,
    /// The complete arguments of the call, as JSON text.
    pub args: &'static str,
}

/// A contract violation, classified. Ordering matters — see `classify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    /// More than one `Finish` was emitted (assertion 1).
    DuplicateFinish,
    /// A `Usage` was emitted after `Finish` (assertion 2).
    UsageAfterFinish,
    /// Any other event, or an `Err`, was emitted after `Finish` (assertion 1).
    EventAfterFinish,
    /// End-of-stream after an observed stop reason emitted no `Finish`
    /// (assertion 3).
    MissingFinish,
    /// A `Finish` was emitted although no stop reason was observed
    /// (assertion 4).
    FinishOnTruncation,
    /// A `Finish` was emitted after cancellation (assertion 5).
    FinishOnCancel,
    /// A `Finish` was emitted after a mid-stream error (assertion 6).
    FinishAfterError,
    /// The subject has in-band termination, or serves
    /// `ErrorBeforeEndSentinel`, but the stream ended with no `Finish`, so the
    /// body cut lost a complete turn.
    /// This is a fidelity expectation for in-band subjects. It is stricter than
    /// the contract, which allows an `Err` with no `Finish` after a cut.
    NoFinishAtTerminalEvent,
    /// An event other than `Usage` followed the first `Err` (assertion 9).
    EventAfterError,
    /// An item came after the trigger item in `CancelOnItem`. A `Finish` among
    /// the followers gives the more specific `FinishOnCancel` instead.
    ///
    /// The rule covers `Ok` and `Err` items. It is the `Model::invoke` contract
    /// (`core/src/model.rs`, SMA-959). It came from the SMA-894 decision: no
    /// stream item after a cancel.
    EventAfterCancel,
    /// A `call_id` carried a number of name-bearing deltas other than one, or
    /// the name did not match the fixture's declared tool name (assertion 7).
    ToolNameNotExactlyOnce {
        /// The call whose name emission was wrong.
        call_id: String,
        /// How many deltas for that `call_id` carried `Some(name)`.
        count: usize,
    },
    /// A `ProviderData` event named a `call_id` for which the stream carried no
    /// `ToolCallDelta` (assertion 8).
    ProviderDataUnknownCall {
        /// The `call_id` that no streamed tool call used.
        call_id: String,
    },
    /// A call's concatenated `args_delta` did not parse as JSON on a stream
    /// that carried a `Finish` (assertion 10).
    ToolArgsNotJson {
        /// The call whose arguments did not parse.
        call_id: String,
    },
    /// The stream did not produce the minimum evidence its scenario requires,
    /// so the assertions would have passed vacuously.
    InsufficientEvidence(&'static str),
    /// The terminal event carried a different `FinishReason` than the
    /// subject's fixture declares, so the bytes served are not the ones the
    /// scenario describes (spec §7.1).
    FinishReasonMismatch {
        /// What the subject's `fixture_finish_reason` declared.
        expected: FinishReason,
        /// What the stream actually emitted.
        observed: FinishReason,
    },
    /// The run order of the reasoning, text and tool channels differs from
    /// the order that the subject's fixture declares. This is a check of
    /// fidelity to the wire, not of the contract, which lets the channels
    /// interleave freely.
    ChannelOrderMismatch {
        /// What the subject's `fixture_channel_order` declared.
        expected: Vec<Channel>,
        /// The runs the stream actually emitted.
        observed: Vec<Channel>,
    },
    /// The observed tool calls, in first-seen `call_id` order, differ from
    /// the calls that the subject's fixture declares, by name or by parsed
    /// arguments. The match is by position, not by `call_id`.
    ToolCallsMismatch {
        /// What the subject's `fixture_calls` declared, as (name, arguments).
        expected: Vec<(String, serde_json::Value)>,
        /// The calls the stream actually emitted, as (name, arguments).
        observed: Vec<(String, serde_json::Value)>,
    },
    /// The stream did not terminate within the per-scenario timeout.
    Timeout,
    /// The subject's `encodes_stop_reason` disagreed with the scenario's own
    /// expectation, so its fixture does not match the script it claims.
    StopReasonDeclarationMismatch {
        /// What the scenario requires.
        expected: bool,
        /// What the subject declared.
        declared: bool,
    },
}

/// Released by the harness once it has observed the gate event, letting the
/// server send the remaining chunks.
pub struct GateHandle {
    /// Signalled by the harness; the server waits on the paired receiver.
    /// Named `tx` rather than `release` so it does not shadow the method below.
    pub(crate) tx: tokio::sync::oneshot::Sender<()>,
}

impl GateHandle {
    /// Let the server send the remaining chunks.
    ///
    /// Returns whether the server was still parked on this gate. `false` means
    /// it had already run its script to the end, so nothing was being withheld
    /// — which is how a cancellation scenario silently degrades into an ungated
    /// one, and why `assert_conforms` reads this value rather than discarding
    /// it.
    pub fn release(self) -> bool {
        self.tx.send(()).is_ok()
    }
}

/// What a subject did with a scenario.
///
/// Declining and being uncaptured are first-class outcomes carrying a mandatory
/// reason, not an `Option` a caller can silently treat as a skip. Neither is
/// served, so no floor or assertion runs for them. The two are not
/// interchangeable: [`Outcome::Declined`] must match [`DECLINED`], and
/// [`Outcome::Uncaptured`] must match [`UNCAPTURED`].
pub enum Outcome {
    /// The subject served the scenario.
    Served {
        /// The stream returned by the subject's `Model::invoke`.
        stream: BoxStream<'static, Result<ModelEvent, ModelError>>,
        /// Present only for the cancellation scenarios.
        gate: Option<GateHandle>,
    },
    /// The wire shape cannot physically occur for this provider, or the
    /// translator does not send the required event of the scenario by design.
    /// The reason is printed in the report and must match the pinned decline
    /// set.
    Declined(&'static str),
    /// The wire shape can occur for this provider, and a capture alone would
    /// let the subject serve it, but no fixture that meets the provenance rule
    /// exists. The reason must match the pinned [`UNCAPTURED`] table.
    Uncaptured(&'static str),
}

/// One provider backend under test.
#[async_trait::async_trait]
pub trait StreamUnderTest {
    /// Stable subject name, e.g. `"openai/chat"`. Used in failure output and to
    /// match rows in the pinned decline set.
    fn name(&self) -> &'static str;

    /// Whether this subject's fixture for `scenario` encodes a stop reason.
    /// Cross-checked against the scenario's own expectation.
    fn encodes_stop_reason(&self, scenario: Scenario) -> bool;

    /// The tool name this subject's tool-call fixtures declare.
    fn fixture_tool_name(&self) -> &'static str;

    /// The `FinishReason` this subject's fixture for `scenario` declares, or
    /// `None` for scenarios that must not produce a `Finish` at all.
    ///
    /// The floor's clean-stop rule checks this value for seven scenarios that
    /// always end with a `Finish`: `CleanStop`, `ToolCallCleanStop`,
    /// `ThinkingToolCallCleanStop`, `ReasoningCleanStop`,
    /// `ParallelToolCallCleanStop`, `ZeroArgToolCallCleanStop`, and
    /// `TruncatedAfterStopReason`, where
    /// assertion 3 requires the buffered stop reason to be flushed at
    /// end-of-stream. `ErrorBeforeEndSentinel` must return `Some(reason)`: the
    /// stream ends with that `Finish` and no `Err`.
    /// `ErrorAfterTerminalEvent` is the one scenario where the
    /// subject chooses: `Some(reason)` means in-band termination (the stream
    /// ends with that `Finish` and no `Err`), and `None` means end-of-body
    /// termination (an `Err` and no `Finish`). A `None` needs a row in
    /// [`END_OF_BODY_TERMINATION`]. Every other scenario must return `None` — a
    /// cancelled or errored stream withholds `Finish`, and a truncation with no
    /// stop reason observed never had one to emit.
    ///
    /// The seven differ in one way only: for the six clean stops a missing
    /// `Finish` fails the floor, whereas for `TruncatedAfterStopReason` it is
    /// `classify`'s `MissingFinish` (the SMA-531 shape). Either way, a `Finish`
    /// that *is* emitted must carry what this method declares.
    ///
    /// Declared per subject rather than inferred suite-side because only the
    /// fixture knows what its bytes encode: a checker that assumed
    /// `CleanStop` ⇒ `Stop` would silently accept a fixture that had been
    /// transcribed with the wrong stop reason.
    fn fixture_finish_reason(&self, scenario: Scenario) -> Option<FinishReason>;

    /// The run order of the reasoning, text and tool channels in this
    /// subject's fixture for `scenario`, read from the capture. `None` means
    /// that the subject makes no claim.
    ///
    /// `ReasoningCleanStop` requires `Some(..)`. For any scenario that returns
    /// `Some(..)`, the floor compares the observed runs with it.
    fn fixture_channel_order(&self, scenario: Scenario) -> Option<&'static [Channel]>;

    /// The tool calls that this subject's fixture for `scenario` carries, in
    /// wire order, read from the capture.
    ///
    /// `ReasoningCleanStop`, `ParallelToolCallCleanStop` and
    /// `ZeroArgToolCallCleanStop` require a non-empty list. Another scenario
    /// can also declare its calls. For a scenario with a non-empty list, the
    /// floor reads the declared tool names from it instead
    /// of from [`StreamUnderTest::fixture_tool_name`], and it compares the
    /// observed calls with it by name and by parsed arguments.
    fn fixture_calls(&self, scenario: Scenario) -> &'static [ExpectedCall];

    /// The trigger for `CancelOnItem`. `None` when the subject does not serve
    /// the scenario.
    ///
    /// A subject that serves `CancelOnItem` and returns `None` fails with
    /// `InsufficientEvidence`. A subject that returns `Some(..)` but does not
    /// serve the scenario (declined or uncaptured) fails, because the value is
    /// stale.
    fn cancel_trigger(&self) -> Option<CancelTrigger>;

    /// Serve `scenario` and return the subject's `Model::invoke` stream.
    async fn stream(&self, scenario: Scenario, cancel: CancellationToken) -> Outcome;
}

/// How long one scenario's drain may run before the suite gives up on it.
///
/// A subject whose stream never terminates is a real bug this suite should
/// catch, and without a bound it would hang `cargo test` rather than fail it.
/// Generous on purpose: it is only ever reached on failure, so it costs nothing
/// on a green run.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a gated stream must stay silent before the harness accepts that the
/// server is parked on the gate and fires cancellation.
///
/// **Why quiescence and not a named gate edge.** The design spec's §6.1 has the
/// harness block on a specific event — a `TokenDelta` for `CancelMidGeneration`,
/// the `Usage` the fixture places after the stop-reason chunk for
/// `CancelAfterStopReason`. That does not survive contact with Anthropic, which
/// emits a `Usage` from `message_start` (`anthropic/stream.rs:79`): "cancel on
/// the first `Usage`" would fire before any stop reason was buffered, and
/// `CancelAfterStopReason` would silently degrade into `CancelMidGeneration` for
/// that subject. Silence is subject-independent, and — unlike an event
/// predicate — is itself positive evidence that the server is withholding.
///
/// **What a slow machine does to it.** Firing *late* (the harness task is
/// descheduled, so the window elapses later in wall-clock terms) is harmless:
/// the server is parked either way and nothing else is in flight. Firing
/// *early* is the dangerous direction, and the timer arms twice with different
/// stakes:
///
/// - **Between two events.** Needs two consecutive pre-gate chunks more than
///   this far apart, which the server does not produce: `feed` pushes every
///   pre-gate chunk into an unbounded channel with no await between them, so
///   they reach the socket back-to-back over loopback. If it ever did happen,
///   the consequence is a weaker test — cancellation at an earlier truncation
///   point — not a red run.
/// - **Before the first event**, which is the arming that can actually fail a
///   run. It covers connect, request, response head and first chunk, with
///   nothing yet consumed. Should *that* window elapse, the token fires having
///   collected nothing and the scenario dies on the "no TokenDelta" floor — a
///   spurious failure, not a weaker test. Sub-millisecond on loopback, but it
///   is the first thing to suspect behind an intermittent cancel-scenario
///   failure, ahead of anything in the provider.
///
/// The `server_was_parked` evidence below is unaffected in every case.
///
/// **`CancelOnItem` cancels on receipt, not on silence.** The wait for its
/// trigger item uses `DRAIN_TIMEOUT`, so a slow machine cannot fire early
/// there. Its control run still uses this window, but only to count the
/// followers of the trigger. The followers of one batch arrive with no network
/// wait between them, so the window cannot cut them off.
const GATE_QUIESCENCE: Duration = Duration::from_millis(400);

/// Run every [`Scenario`] against `subject` and panic on the first thing that
/// does not hold.
///
/// Three guards run in order for each served scenario, and each exists because
/// of a specific way this suite could go quietly useless:
///
/// 1. **The stop-reason declaration is cross-checked.** Assertions 3 and 4 are
///    conditioned on whether a stop reason was observed, and that cannot be
///    inferred from the emitted events — a provider wrongly suppressing
///    `Finish` looks identical to one that correctly never saw a stop reason.
/// 2. **The positive-evidence floors run before the assertions.** A stream that
///    emits nothing satisfies "ends with `Finish`" trivially, so a miswired
///    adapter serving the wrong fixture would otherwise pass every assertion by
///    producing nothing at all.
/// 3. **Then, and only then, the events are classified** by the crate's
///    `classify` function.
///
/// Afterwards the observed declines and uncaptured pairs are compared against
/// the pinned [`DECLINED`] and [`UNCAPTURED`] tables in both directions. So is
/// the end-of-body declaration for `ErrorAfterTerminalEvent`, against
/// [`END_OF_BODY_TERMINATION`].
///
/// `CancelOnItem` has its own path (`run_cancel_on_item`): a control run that
/// proves that the trigger has a follower, then a cancel run. A violation of
/// that path is compared with [`KNOWN_GAPS`] before the suite fails. That
/// table is checked in both directions too.
pub async fn assert_conforms(subject: &impl StreamUnderTest) {
    assert_conforms_with(
        subject,
        DECLINED,
        UNCAPTURED,
        END_OF_BODY_TERMINATION,
        KNOWN_GAPS,
    )
    .await;
}

/// [`assert_conforms`] against explicit pinned tables, so the unit tests can
/// drive the stale-row direction without a real row.
async fn assert_conforms_with(
    subject: &impl StreamUnderTest,
    pinned_declined: &[(&str, Scenario, &str)],
    pinned_uncaptured: &[(&str, Scenario, &str, &str)],
    pinned_end_of_body: &[(&str, &str)],
    pinned_known_gaps: &[(&str, Scenario, KnownViolation, &str)],
) {
    let name = subject.name();
    // Set when the subject serves `CancelOnItem`.
    let mut served_cancel_on_item = false;
    // Problems with `KNOWN_GAPS` rows, reported after the loop.
    let mut gap_problems: Vec<String> = Vec::new();
    // Set when the subject serves `ErrorAfterTerminalEvent`: whether it
    // declared end-of-body termination (no `FinishReason`).
    let mut end_of_body: Option<bool> = None;
    let mut declined: Vec<(Scenario, &'static str)> = Vec::new();
    let mut uncaptured: Vec<(Scenario, &'static str)> = Vec::new();

    for &scenario in Scenario::ALL {
        let cancel = CancellationToken::new();
        let (stream, gate) = match subject.stream(scenario, cancel.clone()).await {
            Outcome::Declined(reason) => {
                declined.push((scenario, reason));
                continue;
            }
            Outcome::Uncaptured(reason) => {
                uncaptured.push((scenario, reason));
                continue;
            }
            Outcome::Served { stream, gate } => (stream, gate),
        };

        let declared = subject.encodes_stop_reason(scenario);
        let expected = scenario.expects_stop_reason();
        if declared != expected {
            fail(
                name,
                scenario,
                &Violation::StopReasonDeclarationMismatch { expected, declared },
                "the subject's fixture does not encode what this scenario requires, so \
                 assertions 3 and 4 would be checked against the wrong condition",
            );
        }

        if scenario == Scenario::CancelOnItem {
            served_cancel_on_item = true;
            let gap = pinned_known_gaps
                .iter()
                .find(|(n, sc, _, _)| *n == name && *sc == scenario);
            match run_cancel_on_item(subject, stream, gate).await {
                Ok(()) => {
                    if let Some((_, _, known, ticket)) = gap {
                        gap_problems.push(format!(
                            "  {name} passes {scenario:?}, but KNOWN_GAPS has a row for it \
                             ({known:?}, {ticket}). The row is stale: remove it, so it cannot \
                             excuse a future regression."
                        ));
                    }
                }
                Err((violation, detail)) => match gap {
                    Some((_, _, known, ticket)) if known.matches(&violation) => {
                        // A known gap. The row and its ticket are the record.
                        eprintln!(
                            "conformance: {name} / {scenario:?} — {violation:?} is a known gap \
                             ({ticket})"
                        );
                    }
                    _ => fail(name, scenario, &violation, &detail),
                },
            }
            continue;
        }

        let cancelled = is_cancel_scenario(scenario);
        if cancelled && gate.is_none() {
            fail(
                name,
                scenario,
                &Violation::InsufficientEvidence(NO_GATE),
                NO_GATE_FIX,
            );
        }

        let Ok(drained) =
            tokio::time::timeout(DRAIN_TIMEOUT, drain(stream, gate, scenario, cancel)).await
        else {
            fail(
                name,
                scenario,
                &Violation::Timeout,
                "the stream never ended. For a cancellation scenario, check that the driver \
                 selects on the cancellation token while awaiting the next chunk; otherwise \
                 check that the script's ending actually closes the body",
            );
        };

        // Check the declaration against the table before the floors. A wrong
        // declaration would otherwise give the floor a misleading diagnosis.
        if scenario == Scenario::ErrorAfterTerminalEvent {
            let declares_end_of_body = subject.fixture_finish_reason(scenario).is_none();
            let has_row = pinned_end_of_body.iter().any(|(n, _)| *n == name);
            end_of_body = Some(declares_end_of_body);
            if declares_end_of_body && !has_row {
                fail(
                    name,
                    scenario,
                    &Violation::InsufficientEvidence(
                        "the subject declares no FinishReason for ErrorAfterTerminalEvent but \
                         has no row in END_OF_BODY_TERMINATION",
                    ),
                    "add a reviewed row, or declare the FinishReason of the terminal event",
                );
            }
            if !declares_end_of_body && has_row {
                fail(
                    name,
                    scenario,
                    &Violation::InsufficientEvidence(
                        "the subject has a row in END_OF_BODY_TERMINATION but declares a \
                         FinishReason for ErrorAfterTerminalEvent",
                    ),
                    "the row is stale: remove it, so it cannot excuse a future regression",
                );
            }
        }

        if let Some(violation) = floor_violation(
            scenario,
            &drained.events,
            subject.fixture_tool_name(),
            subject.fixture_finish_reason(scenario),
            subject.fixture_channel_order(scenario),
            subject.fixture_calls(scenario),
        ) {
            fail(
                name,
                scenario,
                &violation,
                &format!("observed: {}", summarise(&drained.events)),
            );
        }

        if let Some(violation) = drained.cancel_violation() {
            fail(
                name,
                scenario,
                &violation,
                &format!("observed: {}", summarise(&drained.events)),
            );
        }

        if let Some(violation) = classify(&drained.events, scenario, cancelled) {
            fail(
                name,
                scenario,
                &violation,
                &format!("observed: {}", summarise(&drained.events)),
            );
        }
    }

    let expected_declined: Vec<(Scenario, &str)> = pinned_declined
        .iter()
        .filter(|(n, _, _)| *n == name)
        .map(|(_, sc, r)| (*sc, *r))
        .collect();
    let expected_uncaptured: Vec<(Scenario, &str)> = pinned_uncaptured
        .iter()
        .filter(|(n, _, _, _)| *n == name)
        .map(|(_, sc, r, _)| (*sc, *r))
        .collect();

    let mut problems = pinned_problems(PinnedKind::Declined, &declined, &expected_declined);
    problems.extend(pinned_problems(
        PinnedKind::Uncaptured,
        &uncaptured,
        &expected_uncaptured,
    ));
    // The loop checked the declaration of a subject that served the scenario.
    // A row for a subject that did not serve it is stale too.
    if end_of_body.is_none() && pinned_end_of_body.iter().any(|(n, _)| *n == name) {
        problems.push(format!(
            "  {name} has a row in END_OF_BODY_TERMINATION but did not serve \
             ErrorAfterTerminalEvent (declined or uncaptured). The row is stale: remove it, \
             so it cannot excuse a future regression."
        ));
    }
    problems.extend(gap_problems);
    for (_, scenario, known, ticket) in pinned_known_gaps.iter().filter(|(n, _, _, _)| *n == name) {
        if *scenario != Scenario::CancelOnItem {
            problems.push(format!(
                "  KNOWN_GAPS has a row for {name} / {scenario:?} ({known:?}, {ticket}), but \
                 the table applies to CancelOnItem only. Remove the row."
            ));
        } else if !served_cancel_on_item {
            problems.push(format!(
                "  {name} has a row in KNOWN_GAPS ({known:?}, {ticket}) but did not serve \
                 CancelOnItem (declined or uncaptured). The row is stale: remove it, so it \
                 cannot excuse a future regression."
            ));
        }
    }
    if !served_cancel_on_item {
        if let Some(trigger) = subject.cancel_trigger() {
            problems.push(format!(
                "  {name} declares the trigger {trigger:?} but did not serve CancelOnItem \
                 (declined or uncaptured). The trigger is stale: return None from \
                 `cancel_trigger`."
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "conformance: {name} — the observed decline, uncaptured, end-of-body or known-gap set \
         does not match the pinned DECLINED, UNCAPTURED, END_OF_BODY_TERMINATION or KNOWN_GAPS \
         table, or the CancelOnItem trigger does not match the outcome (SMA-533 design §6.2, \
         SMA-567 design §6.4, SMA-895 design, SMA-900 design):\n{}",
        problems.join("\n")
    );
}

/// The `InsufficientEvidence` text for a cancellation scenario served with no
/// gate.
const NO_GATE: &str = "a cancellation scenario was served without a gate, so the whole body \
                       was already on its way and cancellation could not truncate anything";

/// What to do about [`NO_GATE`].
const NO_GATE_FIX: &str =
    "give the script a `gate_after` and hand the `GateHandle` back in `Outcome::Served`";

/// One served item.
type Item = Result<ModelEvent, ModelError>;

/// Run `CancelOnItem` for `subject`, and return the first violation with its
/// detail text. This function calls no `fail()`, so that the caller can compare
/// the violation with [`KNOWN_GAPS`] first.
///
/// `control` and `control_gate` are the first call's stream and gate. The
/// caller has already handled a `Declined` or `Uncaptured` outcome and the
/// stop-reason declaration. This function calls `stream` one more time, with a
/// new token, for the cancel run. `DRAIN_TIMEOUT` applies to each run
/// separately.
///
/// The order of the checks (SMA-900 design, "The harness"):
///
/// 1. `cancel_trigger()` is `Some`.
/// 2. `fixture_finish_reason(CancelOnItem)` is `None`.
/// 3. The control run ([`control_run`]). It proves that the trigger has a
///    follower while the server holds back every later chunk.
/// 4. The cancel run ([`cancel_run`]), up to the release of the gate.
/// 5. The new rule: no item after the trigger. A `Finish` among the followers
///    is `FinishOnCancel`, any other item is `EventAfterCancel`.
/// 6. `classify` on the full event list, with `cancelled = true`.
async fn run_cancel_on_item(
    subject: &impl StreamUnderTest,
    control: BoxStream<'static, Item>,
    control_gate: Option<GateHandle>,
) -> Result<(), (Violation, String)> {
    let scenario = Scenario::CancelOnItem;

    let Some(trigger) = subject.cancel_trigger() else {
        return Err((
            Violation::InsufficientEvidence(
                "the subject serves CancelOnItem but declares no trigger, so the harness does \
                 not know where to cancel",
            ),
            "return Some(trigger) from `cancel_trigger`".to_owned(),
        ));
    };
    if subject.fixture_finish_reason(scenario).is_some() {
        return Err((
            Violation::InsufficientEvidence(
                "the subject declares a FinishReason for CancelOnItem, but a cancelled stream \
                 must withhold Finish",
            ),
            "return None from `fixture_finish_reason` for CancelOnItem".to_owned(),
        ));
    }

    let Some(control_gate) = control_gate else {
        return Err((
            Violation::InsufficientEvidence(NO_GATE),
            NO_GATE_FIX.to_owned(),
        ));
    };
    let Ok(control_prefix) =
        tokio::time::timeout(DRAIN_TIMEOUT, control_run(control, control_gate, trigger)).await
    else {
        return Err((
            Violation::Timeout,
            format!(
                "the control run never ended. Check that the trigger {trigger:?} arrives before \
                 the gate, and that the script's ending closes the body"
            ),
        ));
    };
    let control_prefix = control_prefix?;

    let cancel = CancellationToken::new();
    let (stream, gate) = match subject.stream(scenario, cancel.clone()).await {
        Outcome::Served { stream, gate } => (stream, gate),
        Outcome::Declined(_) | Outcome::Uncaptured(_) => {
            return Err((
                Violation::InsufficientEvidence(
                    "the second call did not serve CancelOnItem, so the two runs served \
                     different streams",
                ),
                "serve the scenario on every call".to_owned(),
            ));
        }
    };
    let Some(gate) = gate else {
        return Err((
            Violation::InsufficientEvidence(
                "the cancel run was served without a gate, so the whole body was already on its \
                 way and the cancel could not withhold anything",
            ),
            NO_GATE_FIX.to_owned(),
        ));
    };
    let Ok(events) = tokio::time::timeout(
        DRAIN_TIMEOUT,
        cancel_run(stream, gate, trigger, cancel, &control_prefix),
    )
    .await
    else {
        return Err((
            Violation::Timeout,
            "the cancel run never ended. Check that the driver selects on the cancellation \
             token while it waits for the next chunk"
                .to_owned(),
        ));
    };
    let events = events?;

    if let Some(violation) = classify(&events, scenario, true) {
        return Err((violation, format!("observed: {}", summarise(&events))));
    }
    Ok(())
}

/// The control run of `CancelOnItem`. The harness does not cancel.
///
/// Read items until the trigger arrives. Then count the items that arrive
/// before the stream falls quiet for `GATE_QUIESCENCE`, or ends. The gate still
/// holds, so these followers come from the trigger's chunk. Then release the
/// gate and drain the stream. The items after the release are not classified:
/// this run only collects evidence.
///
/// A stream that ends by itself while the gate holds is not a failure. Some
/// loops return at an in-band terminal event (for example litellm and gemini
/// at `[DONE]`). The release still proves that the server was parked.
///
/// Returns the `Debug` text of the items before the trigger, for comparison
/// with the cancel run. The function compares the `Debug` text, not the
/// `summarise` text. A different `TokenDelta` text or `Usage` value makes a
/// different stream.
async fn control_run(
    mut stream: BoxStream<'static, Item>,
    gate: GateHandle,
    trigger: CancelTrigger,
) -> Result<String, (Violation, String)> {
    let mut before = read_to_trigger(&mut stream, trigger).await?;
    // Only the items before the trigger are compared with the cancel run.
    before.pop();

    let mut followers: Vec<Item> = Vec::new();
    let mut ended = false;
    loop {
        match tokio::time::timeout(GATE_QUIESCENCE, stream.next()).await {
            Ok(Some(item)) => followers.push(item),
            Ok(None) => {
                ended = true;
                break;
            }
            Err(_) => break,
        }
    }
    if followers.is_empty() {
        return Err((
            Violation::InsufficientEvidence(
                "the trigger item has no follower in its chunk, so a cancel on it withholds \
                 nothing",
            ),
            format!(
                "trigger {trigger:?}; before the trigger: {}. Choose a trigger whose first \
                 match has a follower from the same upstream event, and put the gate directly \
                 after the trigger's chunk",
                summarise(&before)
            ),
        ));
    }
    if !gate.release() {
        return Err((
            Violation::InsufficientEvidence(
                "the server was not parked on the gate in the control run, so the gate withheld \
                 nothing",
            ),
            format!(
                "trigger {trigger:?}; followers: {}. Put the gate directly after the trigger's \
                 chunk",
                summarise(&followers)
            ),
        ));
    }
    if !ended {
        while stream.next().await.is_some() {}
    }
    Ok(format!("{before:?}"))
}

/// The cancel run of `CancelOnItem`.
///
/// Read items until the trigger arrives, and fire the token directly, before
/// the next poll. The items before the trigger must equal the ones of the
/// control run. Then drain the stream while the gate still holds, and release
/// the gate. Every item after the trigger breaks the new rule.
///
/// Returns the full event list for `classify`.
async fn cancel_run(
    mut stream: BoxStream<'static, Item>,
    gate: GateHandle,
    trigger: CancelTrigger,
    cancel: CancellationToken,
    control_prefix: &str,
) -> Result<Vec<Item>, (Violation, String)> {
    let mut events = read_to_trigger(&mut stream, trigger).await?;
    let trigger_item = events
        .pop()
        .expect("read_to_trigger returns the trigger as the last item");
    cancel.cancel();

    let prefix = format!("{events:?}");
    if prefix != control_prefix {
        return Err((
            Violation::InsufficientEvidence(
                "the two runs served different streams before the trigger, so the control run \
                 proves nothing about the cancel run",
            ),
            format!("control run: {control_prefix}; cancel run: {prefix}"),
        ));
    }
    events.push(trigger_item);

    let mut followers: Vec<Item> = Vec::new();
    while let Some(item) = stream.next().await {
        followers.push(item);
    }

    if !gate.release() {
        return Err((
            Violation::InsufficientEvidence(
                "the server was not parked on the gate in the cancel run, so the cancel withheld \
                 nothing",
            ),
            format!("observed: {}", summarise(&events)),
        ));
    }

    if !followers.is_empty() {
        let violation = if followers
            .iter()
            .any(|item| matches!(item, Ok(ModelEvent::Finish { .. })))
        {
            Violation::FinishOnCancel
        } else {
            Violation::EventAfterCancel
        };
        return Err((
            violation,
            format!(
                "trigger {trigger:?}; observed before the cancel: {}; observed after the \
                 cancel: {}. Check the cancellation token between the items that one upstream \
                 event gives",
                summarise(&events),
                summarise(&followers)
            ),
        ));
    }
    Ok(events)
}

/// Read `stream` up to and including the first item that matches `trigger`.
/// The returned list ends with the trigger.
async fn read_to_trigger(
    stream: &mut BoxStream<'static, Item>,
    trigger: CancelTrigger,
) -> Result<Vec<Item>, (Violation, String)> {
    let mut items: Vec<Item> = Vec::new();
    loop {
        let Some(item) = stream.next().await else {
            return Err((
                Violation::InsufficientEvidence(
                    "the trigger item never arrived, so the harness had nothing to cancel on",
                ),
                format!("trigger {trigger:?}; observed: {}", summarise(&items)),
            ));
        };
        let is_trigger = matches!(&item, Ok(event) if trigger.matches(event));
        items.push(item);
        if is_trigger {
            return Ok(items);
        }
    }
}

/// Whether `scenario` cancels the stream part-way through.
fn is_cancel_scenario(scenario: Scenario) -> bool {
    matches!(
        scenario,
        Scenario::CancelMidGeneration | Scenario::CancelAfterStopReason | Scenario::CancelOnItem
    )
}

/// Everything one scenario's drain observed.
struct Drained {
    /// The events the subject's stream produced, in order.
    events: Vec<Result<ModelEvent, ModelError>>,
    /// Present only for a cancellation scenario.
    cancel: Option<CancelEvidence>,
}

/// Proof that a cancellation scenario actually cancelled something.
///
/// Dropping a [`GateHandle`] releases the body, so a cancellation scenario can
/// silently degrade into an ungated one — the whole script plays out, the
/// stream ends on its own, and the assertions pass without cancellation ever
/// having been exercised. Both fields below are recorded so that degradation
/// fails loudly instead.
struct CancelEvidence {
    /// The stream fell quiet, so the harness fired the cancellation token.
    /// `false` means the stream ended by itself first.
    fired: bool,
    /// The server was still parked on the gate when the stream ended, so the
    /// rest of the script was never delivered.
    server_was_parked: bool,
}

impl Drained {
    /// The missing-evidence violation for a cancellation scenario, if any.
    fn cancel_violation(&self) -> Option<Violation> {
        let evidence = self.cancel.as_ref()?;
        if !evidence.fired {
            return Some(Violation::InsufficientEvidence(
                "the stream ended on its own before cancellation was fired, so this scenario \
                 tested no cancellation at all",
            ));
        }
        if !evidence.server_was_parked {
            return Some(Violation::InsufficientEvidence(
                "the server had already run its script to the end when the stream finished, so \
                 cancellation truncated nothing",
            ));
        }
        None
    }
}

/// Drain one scenario's stream, cancelling part-way through when the scenario
/// calls for it.
///
/// For a cancellation scenario the sequence is: read every event the server
/// sent before the gate; wait for the stream to fall quiet, which is what
/// proves the server is withholding; fire the token; read whatever the driver
/// still emits; and only then release the gate — the release is what reports
/// whether the server really was parked on it.
///
/// The gate is deliberately *not* released before cancelling. Releasing first
/// would put the rest of the script on the wire in a race with the token, so a
/// correct driver could emit `Finish` from an already-delivered terminator
/// before it ever observed the cancellation, and the suite would report
/// `FinishOnCancel` against provider code that did nothing wrong.
///
/// `CancelOnItem` does not use this function. It cancels on receipt of its
/// trigger item, not on silence (`run_cancel_on_item`).
async fn drain(
    mut stream: BoxStream<'static, Result<ModelEvent, ModelError>>,
    gate: Option<GateHandle>,
    scenario: Scenario,
    cancel: CancellationToken,
) -> Drained {
    let mut events = Vec::new();

    if !is_cancel_scenario(scenario) {
        // Safety valve: a non-cancel scenario has nothing to synchronise on, so
        // an unreleased gate would stall the body until the timeout.
        if let Some(gate) = gate {
            gate.release();
        }
        while let Some(event) = stream.next().await {
            events.push(event);
        }
        return Drained {
            events,
            cancel: None,
        };
    }

    let mut fired = false;
    loop {
        match tokio::time::timeout(GATE_QUIESCENCE, stream.next()).await {
            Ok(Some(event)) => events.push(event),
            // The stream ended by itself: the gate withheld nothing.
            Ok(None) => break,
            Err(_) => {
                // The stream has fallen silent, so the server is parked on the
                // gate. Fire the token while STILL HOLDING the gate. Do not
                // "simplify" this by releasing first: that puts the rest of the
                // script on the wire in a race with the token, so a correct
                // driver can emit `Finish` from an already-delivered terminator
                // before it ever observes the cancellation — and the suite would
                // report `FinishOnCancel` against provider code that did nothing
                // wrong, intermittently, depending on machine load. Holding is
                // also what makes the truncation provable further down.
                cancel.cancel();
                fired = true;
                break;
            }
        }
    }

    if fired {
        while let Some(event) = stream.next().await {
            events.push(event);
        }
    }

    let server_was_parked = gate.is_some_and(GateHandle::release);
    Drained {
        events,
        cancel: Some(CancelEvidence {
            fired,
            server_was_parked,
        }),
    }
}

/// The positive-evidence floor for `scenario`, per spec §7.1.
///
/// Each floor asserts only the *vacuity* direction — too little evidence to
/// have tested anything. Excess is left to `classify`, which has a specific
/// name for it: two `Finish` events are a `DuplicateFinish`, and two
/// name-bearing deltas for one call are a `ToolNameNotExactlyOnce` (the exact
/// SMA-550 shape). A floor that also rejected the excess would mask both behind
/// `InsufficientEvidence`, which is the wrong diagnosis for a stream that
/// emitted too much.
///
/// The `Err` floor follows the same rule. It reports only a missing `Err` in
/// an error scenario. A second `Err` is left to assertion 9
/// (`EventAfterError`), which classifies it.
///
/// Two further floors report missing evidence only: no `Err` outside the two
/// error scenarios, `ErrorAfterTerminalEvent` and `ErrorBeforeEndSentinel`
/// (cancellation scenarios included), and a `Usage` in `CleanStop`.
///
/// `ErrorAfterTerminalEvent` has two rules, chosen by `finish_reason`. With
/// `Some(reason)` (in-band termination), the stream needs a `Finish`
/// (`NoFinishAtTerminalEvent`), a `Usage`, and a first `Finish` with `reason`.
/// An `Err` after the `Finish` is left to `classify` (`EventAfterFinish`). With
/// `None` (end-of-body termination), the stream needs an `Err`, and a `Finish`
/// with no `Err` means that the table `END_OF_BODY_TERMINATION` is stale.
///
/// `ErrorBeforeEndSentinel` has the in-band rule only. With `None`, it always
/// fails as `InsufficientEvidence`.
///
/// `ReasoningCleanStop` has two more floors: at least one `ReasoningDelta`,
/// and a declared channel order. When a subject declares a channel order
/// (`channel_order`), the observed runs of `ReasoningDelta`, `TokenDelta` and
/// `ToolCallDelta` must equal it, or the result is `ChannelOrderMismatch`.
/// That check is about fidelity to the wire order, not about the contract: the
/// contract lets the three channels interleave freely
/// (`core/src/model.rs:56-57`). An empty delta still counts as a run, because a
/// real wire can carry one and the translator passes it on.
///
/// Declared calls (`calls`, from `fixture_calls`). For a scenario with a
/// non-empty list, the "declared name is present" floor requires every
/// declared name instead of the one `tool_name`. The observed calls, in
/// first-seen `call_id` order, must then equal the declared calls by name and
/// by parsed arguments, or the result is `ToolCallsMismatch`. The match is by
/// position, not by `call_id`, because a subject cannot always declare the ids
/// that its translator makes. A call whose arguments do not parse is skipped,
/// so that assertion 10 reports it under its exact `call_id`.
/// `ReasoningCleanStop`, `ParallelToolCallCleanStop` and
/// `ZeroArgToolCallCleanStop` must declare a non-empty list.
/// `ParallelToolCallCleanStop` also requires two or more distinct non-blank
/// `call_id`s.
///
/// The ticket proposed a floor that required `Usage` and `Finish` to be
/// adjacent and terminal in `CleanStop`. That floor was replaced. It cannot see
/// the Bedrock `metadata`/`messageStop` swap, because both orders give the same
/// `Usage, Finish` event sequence. It cannot see the SMA-522 fixture mistake,
/// because `openai/chat` and `litellm` buffer `Finish` to end-of-stream. All
/// six subjects already passed it. The core contract also lets `Usage` appear
/// anywhere (design spec section 3.2).
///
/// The `FinishReason` check also lives here rather than in `classify`, and
/// must: `classify` has no fixture knowledge and its signature is fixed, while
/// the reason a `Finish` should carry is exactly a property of the bytes the
/// subject transcribed.
fn floor_violation(
    scenario: Scenario,
    events: &[Result<ModelEvent, ModelError>],
    tool_name: &str,
    finish_reason: Option<FinishReason>,
    channel_order: Option<&[Channel]>,
    calls: &[ExpectedCall],
) -> Option<Violation> {
    match scenario {
        // `run_cancel_on_item` has its own evidence checks and does not call
        // this function. The early return keeps a generic floor (for example
        // "no Err") from reporting an `Err` after the trigger as
        // `InsufficientEvidence` instead of `EventAfterCancel`.
        Scenario::CancelOnItem => return None,
        Scenario::CleanStop
        | Scenario::TruncatedAfterStopReason
        | Scenario::TruncatedMidGeneration
        | Scenario::ErrorMidGeneration
        | Scenario::ErrorAfterStopReason
        | Scenario::ErrorAfterTerminalEvent
        | Scenario::ErrorBeforeEndSentinel
        | Scenario::CancelMidGeneration
        | Scenario::CancelAfterStopReason => {
            if !events
                .iter()
                .any(|e| matches!(e, Ok(ModelEvent::TokenDelta { .. })))
            {
                return Some(Violation::InsufficientEvidence(
                    "no TokenDelta: a stream that emitted no text passes every ordering \
                     assertion vacuously",
                ));
            }
        }
        Scenario::FragmentedToolName
        | Scenario::ToolCallCleanStop
        | Scenario::ThinkingToolCallCleanStop
        | Scenario::ReasoningCleanStop
        | Scenario::ParallelToolCallCleanStop
        | Scenario::ZeroArgToolCallCleanStop => {
            if !events
                .iter()
                .any(|e| matches!(e, Ok(ModelEvent::ToolCallDelta { .. })))
            {
                return Some(Violation::InsufficientEvidence(
                    "no ToolCallDelta: a tool scenario that emitted no tool call passes \
                     assertion 7 vacuously",
                ));
            }
            // With declared calls, every declared name must be present.
            // Without them, the one `fixture_tool_name` must be.
            let declared_names: Vec<&str> = if calls.is_empty() {
                vec![tool_name]
            } else {
                calls.iter().map(|call| call.name).collect()
            };
            let named = |wanted: &str| {
                events.iter().any(|e| {
                    matches!(e, Ok(ModelEvent::ToolCallDelta { name: Some(name), .. }) if name == wanted)
                })
            };
            if !declared_names.into_iter().all(named) {
                return Some(Violation::InsufficientEvidence(
                    "no ToolCallDelta carried the tool name this subject declares, so the \
                     fixture served is not the one the scenario describes",
                ));
            }
        }
    }

    if matches!(
        scenario,
        Scenario::ReasoningCleanStop
            | Scenario::ParallelToolCallCleanStop
            | Scenario::ZeroArgToolCallCleanStop
    ) && calls.is_empty()
    {
        return Some(Violation::InsufficientEvidence(
            "the subject declares no calls for a scenario that compares its calls, so the \
             call comparison would compare nothing",
        ));
    }

    if matches!(scenario, Scenario::ParallelToolCallCleanStop) {
        let mut ids: Vec<&str> = Vec::new();
        for event in events {
            if let Ok(ModelEvent::ToolCallDelta { call_id, .. }) = event {
                if !call_id.trim().is_empty() && !ids.contains(&call_id.as_str()) {
                    ids.push(call_id);
                }
            }
        }
        if ids.len() < 2 {
            return Some(Violation::InsufficientEvidence(
                "fewer than two distinct non-blank call_ids: a parallel scenario that \
                 streamed one call did not serve parallel calls",
            ));
        }
    }

    if !calls.is_empty() {
        if let Some(violation) = calls_mismatch(events, calls) {
            return Some(violation);
        }
    }

    // Assertion 8 checks every call-scoped `ProviderData` against the streamed
    // calls. With none in the stream it passes with no evidence, so this
    // scenario requires at least one.
    if matches!(scenario, Scenario::ThinkingToolCallCleanStop)
        && !events.iter().any(|e| {
            matches!(
                e,
                Ok(ModelEvent::ProviderData {
                    call_id: Some(_),
                    ..
                })
            )
        })
    {
        return Some(Violation::InsufficientEvidence(
            "no call-scoped ProviderData: assertion 8 would pass vacuously",
        ));
    }

    if matches!(scenario, Scenario::ReasoningCleanStop) {
        if !events
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::ReasoningDelta { .. })))
        {
            return Some(Violation::InsufficientEvidence(
                "no ReasoningDelta: a reasoning scenario that emitted no reasoning passes the \
                 channel-order check with no reasoning run in it",
            ));
        }
        if channel_order.is_none() {
            return Some(Violation::InsufficientEvidence(
                "the subject declares no channel order for a reasoning scenario, so the \
                 channel-order check would compare nothing",
            ));
        }
    }

    if let Some(expected) = channel_order {
        let observed = channel_runs(events);
        if observed != expected {
            return Some(Violation::ChannelOrderMismatch {
                expected: expected.to_vec(),
                observed,
            });
        }
    }

    // `CancelAfterStopReason` is the one degradation with no other detector.
    // `gate: None`, `fired` and `server_was_parked` all catch a cancellation
    // that withheld nothing, but none of them catches a gate placed one chunk
    // *too early* — withholding the stop-reason chunk and the usage chunk after
    // it. The stream then carries only `TokenDelta`s, quiesces, cancels, and
    // passes everything: the scenario silently ran `CancelMidGeneration` and
    // never exercised the case it exists for, a driver wrongly flushing a
    // *buffered* stop reason on cancel. The usage chunk is the fixture's own
    // marker for "the stop reason has gone past", so requiring it discriminates
    // a misplaced gate.
    //
    // Narrowing, recorded rather than implied: this is **vacuous for
    // anthropic**, whose `message_start` emits a `Usage` before any content
    // (`anthropic/stream.rs:71-85`), so the floor passes there no matter where
    // the gate sits. Anthropic's guarantee has to come from its fixture's
    // provenance comment instead — the transcription must show the gate sitting
    // after `message_delta`.
    //
    // Same narrowing applies to **gemini**, for the same shape of reason:
    // real Gemini traffic carries `usageMetadata` on every chunk, not only
    // the terminal one (see the `gemini` module's "`usageMetadata` appears
    // on every chunk" doc), so this floor is satisfied trivially there too —
    // its guarantee likewise rests on the gate placement documented at the
    // `CancelAfterStopReason` scenario site, not on this floor.
    if matches!(scenario, Scenario::CancelAfterStopReason)
        && !events
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::Usage { .. })))
    {
        return Some(Violation::InsufficientEvidence(
            "no Usage: this scenario's script places a usage chunk after the stop-reason \
             chunk and gates on it, so a stream with no Usage was cancelled before the stop \
             reason was ever buffered — it ran CancelMidGeneration under another name",
        ));
    }

    if matches!(
        scenario,
        Scenario::CleanStop
            | Scenario::TruncatedAfterStopReason
            | Scenario::ToolCallCleanStop
            | Scenario::ThinkingToolCallCleanStop
            | Scenario::ReasoningCleanStop
            | Scenario::ParallelToolCallCleanStop
            | Scenario::ZeroArgToolCallCleanStop
    ) {
        // The first `Finish` on purpose: a second one is a `DuplicateFinish`,
        // which `classify` names precisely, and checking the reason on the
        // first is what tells a wrong fixture from a wrong driver.
        let observed = events.iter().find_map(|event| match event {
            Ok(ModelEvent::Finish { reason }) => Some(reason.clone()),
            _ => None,
        });
        match observed {
            // Only the two *clean stop* scenarios floor the absence of a
            // `Finish`. For `TruncatedAfterStopReason` the absence is assertion
            // 3 — the SMA-531 shape — which `classify` reports as
            // `MissingFinish`; a floor here would mask the one bug class that
            // scenario exists to catch behind `InsufficientEvidence`.
            None if matches!(
                scenario,
                Scenario::CleanStop
                    | Scenario::ToolCallCleanStop
                    | Scenario::ThinkingToolCallCleanStop
                    | Scenario::ReasoningCleanStop
                    | Scenario::ParallelToolCallCleanStop
                    | Scenario::ZeroArgToolCallCleanStop
            ) =>
            {
                return Some(Violation::InsufficientEvidence(
                    "no Finish: a clean stop that never terminated proves nothing about \
                     terminality",
                ));
            }
            None => {}
            Some(observed) => {
                let Some(expected) = finish_reason.clone() else {
                    return Some(Violation::InsufficientEvidence(
                        "this scenario must end with a Finish, but the subject declares no \
                         FinishReason for it, so its fixture is not the one the scenario \
                         describes",
                    ));
                };
                if observed != expected {
                    return Some(Violation::FinishReasonMismatch { expected, observed });
                }
            }
        }
    }

    if matches!(
        scenario,
        Scenario::ErrorAfterTerminalEvent | Scenario::ErrorBeforeEndSentinel
    ) {
        let first_finish = events.iter().find_map(|event| match event {
            Ok(ModelEvent::Finish { reason }) => Some(reason.clone()),
            _ => None,
        });
        let has_err = events.iter().any(Result::is_err);
        match finish_reason.clone() {
            // In-band termination: the cut after the terminal event must not
            // cost the turn its `Finish`.
            Some(expected) => {
                let Some(observed) = first_finish else {
                    return Some(Violation::NoFinishAtTerminalEvent);
                };
                // Any event after the first `Finish` is for `classify`, which
                // names it (`EventAfterFinish`, `UsageAfterFinish`,
                // `DuplicateFinish`). A floor result here would hide that
                // name, for example when the stream also lost its `Usage`.
                let finish_at = events
                    .iter()
                    .position(|e| matches!(e, Ok(ModelEvent::Finish { .. })));
                if finish_at.is_some_and(|at| at + 1 < events.len()) {
                    return None;
                }
                // This floor is vacuous for anthropic, whose `message_start`
                // emits a `Usage` before any content. There only the `Finish`
                // check above and the guard test prove that `message_stop` was
                // served.
                if !events
                    .iter()
                    .any(|e| matches!(e, Ok(ModelEvent::Usage { .. })))
                {
                    return Some(Violation::InsufficientEvidence(
                        "no Usage after a body cut: the script carries the usage chunk, so a \
                         stream without one did not serve the scenario's bytes",
                    ));
                }
                if observed != expected {
                    return Some(Violation::FinishReasonMismatch { expected, observed });
                }
            }
            // This scenario has no end-of-body termination.
            None if scenario == Scenario::ErrorBeforeEndSentinel => {
                return Some(Violation::InsufficientEvidence(
                    "ErrorBeforeEndSentinel needs a declared FinishReason",
                ));
            }
            // End-of-body termination: the cut is the terminator.
            None => {
                if !has_err && first_finish.is_none() {
                    return Some(Violation::InsufficientEvidence(
                        "an error scenario must yield an Err: none means the aborted body was \
                         read as a clean end-of-stream",
                    ));
                }
                if !has_err {
                    return Some(Violation::InsufficientEvidence(
                        "the subject declares end-of-body termination (no FinishReason) but \
                         emitted a Finish; if the driver now ends the turn in-band, move it \
                         out of END_OF_BODY_TERMINATION and declare Some(reason)",
                    ));
                }
            }
        }
    }

    // Outside the two error scenarios, `ErrorAfterTerminalEvent` and
    // `ErrorBeforeEndSentinel` no `Err` is expected. This is a fidelity
    // floor on the scripts, stricter than the contract: a translator may
    // legally turn a truncated body into an `Err`, but the scripts of the
    // clean scenarios do not do so. Without this, a
    // script that errors in a clean scenario would reach `classify` looking
    // like an error-scenario shape (the SMA-533 section 6 claim that a
    // truncated body "will not be mis-reported as" an error depends on it).
    // This also covers both cancellation scenarios.
    if !matches!(
        scenario,
        Scenario::ErrorMidGeneration
            | Scenario::ErrorAfterStopReason
            | Scenario::ErrorAfterTerminalEvent
            | Scenario::ErrorBeforeEndSentinel
    ) && events.iter().any(Result::is_err)
    {
        return Some(Violation::InsufficientEvidence(
            "an Err outside an error scenario: this scenario's script is not an error \
             script, so the stream did not serve the bytes the scenario describes",
        ));
    }

    // Every `CleanStop` script carries usage. A stream without one did not
    // serve the scenario's bytes.
    if matches!(scenario, Scenario::CleanStop)
        && !events
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::Usage { .. })))
    {
        return Some(Violation::InsufficientEvidence(
            "no Usage in CleanStop: every CleanStop script carries usage, so a stream \
             without one did not serve the scenario's bytes",
        ));
    }

    if matches!(
        scenario,
        Scenario::ErrorMidGeneration | Scenario::ErrorAfterStopReason
    ) && !events.iter().any(Result::is_err)
    {
        return Some(Violation::InsufficientEvidence(
            "an error scenario must yield an Err: none means the aborted body was read as a \
             clean end-of-stream",
        ));
    }

    None
}

/// The `ToolCallsMismatch` check: the observed calls, in first-seen `call_id`
/// order, against the declared `calls`, by position.
///
/// Each observed call is its group's first name and its `args_delta`s
/// concatenated in stream order, blank or whitespace-only read as `{}` (the
/// accumulator's rule). A call whose arguments do not parse is skipped, so
/// that assertion 10 in `classify` reports it under its exact `call_id`. When
/// another position mismatches, the reported `observed` list shows such a
/// call's arguments as `null`. A declared call whose `args` do not parse is a
/// bug in the subject's table, so it panics.
fn calls_mismatch(
    events: &[Result<ModelEvent, ModelError>],
    calls: &[ExpectedCall],
) -> Option<Violation> {
    // (call_id, first name, concatenated arguments), in first-seen order.
    let mut groups: Vec<(&str, Option<&str>, String)> = Vec::new();
    for event in events {
        if let Ok(ModelEvent::ToolCallDelta {
            call_id,
            name,
            args_delta,
        }) = event
        {
            let at = match groups.iter().position(|(id, _, _)| id == call_id) {
                Some(at) => at,
                None => {
                    groups.push((call_id, None, String::new()));
                    groups.len() - 1
                }
            };
            let group = &mut groups[at];
            if group.1.is_none() {
                group.1 = name.as_deref();
            }
            group.2.push_str(args_delta);
        }
    }

    let expected: Vec<(String, serde_json::Value)> = calls
        .iter()
        .map(|call| {
            let args = serde_json::from_str(call.args).unwrap_or_else(|err| {
                panic!(
                    "the declared arguments of {:?} are not JSON ({err}): {:?}",
                    call.name, call.args
                )
            });
            (call.name.to_owned(), args)
        })
        .collect();

    // `None` marks a call whose arguments do not parse.
    let observed: Vec<(String, Option<serde_json::Value>)> = groups
        .into_iter()
        .map(|(_, name, args)| {
            let source = if args.trim().is_empty() {
                "{}"
            } else {
                args.as_str()
            };
            (
                name.unwrap_or_default().to_owned(),
                serde_json::from_str(source).ok(),
            )
        })
        .collect();

    let matches = observed.len() == expected.len()
        && observed.iter().zip(&expected).all(
            |((name, args), (want_name, want_args))| match args {
                // Left to assertion 10.
                None => true,
                Some(args) => name == want_name && args == want_args,
            },
        );
    if matches {
        return None;
    }
    Some(Violation::ToolCallsMismatch {
        expected,
        observed: observed
            .into_iter()
            .map(|(name, args)| (name, args.unwrap_or(serde_json::Value::Null)))
            .collect(),
    })
}

/// The runs of same-channel events in `events`, in stream order. Every event
/// that is not a `ReasoningDelta`, `TokenDelta` or `ToolCallDelta` is ignored,
/// and adjacent events of one channel merge into one run. An empty delta
/// counts like any other.
fn channel_runs(events: &[Result<ModelEvent, ModelError>]) -> Vec<Channel> {
    let mut runs: Vec<Channel> = Vec::new();
    for event in events {
        let channel = match event {
            Ok(ModelEvent::ReasoningDelta { .. }) => Channel::Reasoning,
            Ok(ModelEvent::TokenDelta { .. }) => Channel::Text,
            Ok(ModelEvent::ToolCallDelta { .. }) => Channel::Tool,
            _ => continue,
        };
        if runs.last() != Some(&channel) {
            runs.push(channel);
        }
    }
    runs
}

/// Which pinned table a comparison concerns.
#[derive(Debug, Clone, Copy)]
enum PinnedKind {
    /// The [`DECLINED`] table.
    Declined,
    /// The [`UNCAPTURED`] table.
    Uncaptured,
}

/// Compare the pairs this subject actually produced against the pinned rows
/// for it, and return one problem line per difference, in either direction.
///
/// Both directions matter. An unexpected pair is the escape hatch this pinning
/// exists to close. A pinned pair that stopped happening matters just as much:
/// the subject now serves that scenario, so the table is lying about the
/// provider — and the row would go on excusing a future regression.
fn pinned_problems(
    kind: PinnedKind,
    observed: &[(Scenario, &'static str)],
    expected: &[(Scenario, &str)],
) -> Vec<String> {
    let (word, table) = match kind {
        PinnedKind::Declined => ("decline", "DECLINED"),
        PinnedKind::Uncaptured => ("uncaptured", "UNCAPTURED"),
    };
    let mut problems: Vec<String> = Vec::new();

    for (scenario, reason) in observed {
        match expected.iter().find(|(s, _)| s == scenario) {
            None => problems.push(match kind {
                PinnedKind::Declined => format!(
                    "  unexpected decline of {scenario:?} ({reason:?}). Declining is for a \
                     wire shape that cannot physically occur, or for a required event that \
                     the translator does not send by design — if that is the case here, add \
                     a reviewed row to DECLINED; otherwise serve the scenario."
                ),
                PinnedKind::Uncaptured => format!(
                    "  unexpected uncaptured of {scenario:?} ({reason:?}). Uncaptured is for a \
                     wire shape that can occur but has no fixture with provenance yet — add a \
                     reviewed row to UNCAPTURED with a follow-up issue; otherwise serve the \
                     scenario."
                ),
            }),
            Some((_, pinned)) if pinned != reason => problems.push(format!(
                "  {word} reason for {scenario:?} drifted: {table} says {pinned:?}, the \
                 subject said {reason:?}"
            )),
            Some(_) => {}
        }
    }

    let past = match kind {
        PinnedKind::Declined => "declined",
        PinnedKind::Uncaptured => "uncaptured",
    };
    for (scenario, reason) in expected {
        if !observed.iter().any(|(s, _)| s == scenario) {
            problems.push(format!(
                "  {scenario:?} is pinned as {past} ({reason:?}) but the subject did not \
                 report it so. The row is stale: remove it, so it cannot excuse a future \
                 regression."
            ));
        }
    }

    problems
}

/// Panic naming the subject, the scenario and the violation.
///
/// Tasks registering a new subject read these while transcribing fixtures, so
/// the message carries what to look at, not just what failed.
fn fail(subject: &str, scenario: Scenario, violation: &Violation, detail: &str) -> ! {
    panic!("conformance: {subject} / {scenario:?} — {violation:?}\n  {detail}");
}

/// A one-line summary of what a stream emitted, for failure output.
fn summarise(events: &[Result<ModelEvent, ModelError>]) -> String {
    if events.is_empty() {
        return "<nothing>".to_owned();
    }
    events
        .iter()
        .map(|event| match event {
            Ok(ModelEvent::TokenDelta { .. }) => "TokenDelta".to_owned(),
            Ok(ModelEvent::ReasoningDelta { .. }) => "ReasoningDelta".to_owned(),
            Ok(ModelEvent::ToolCallDelta { call_id, name, .. }) => match name {
                Some(name) => format!("ToolCallDelta({call_id}, name={name})"),
                None => format!("ToolCallDelta({call_id})"),
            },
            Ok(ModelEvent::Usage { .. }) => "Usage".to_owned(),
            Ok(ModelEvent::Finish { reason }) => format!("Finish({reason:?})"),
            Ok(other) => format!("{other:?}"),
            Err(err) => format!("Err({err:?})"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{conforming, TOOL_NAME};
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use tokio::sync::oneshot;

    /// `Scenario::ALL` is a hand-written const with nothing tying it to the
    /// `Scenario` enum: the six registered subjects' `script` and
    /// `fixture_finish_reason` matches are exhaustive over `Scenario` and so
    /// break at compile time the moment a variant is added, but `ALL` itself
    /// is just an array literal — a variant added there and nowhere else
    /// would compile clean and simply never run in `assert_conforms`, with
    /// every subject staying green.
    ///
    /// The `match` below is exhaustive over the `Scenario` *type*, so it
    /// fails to compile as soon as the enum grows a variant not named in
    /// this list, independent of what this list or `ALL` contains at
    /// runtime. That forces every variant to be named here, and each one is
    /// then checked directly against `ALL`, so a variant the type has but
    /// `ALL` is missing — freshly added, or dropped by accident — fails this
    /// test instead of silently never running.
    #[test]
    fn scenario_all_is_exhaustive() {
        for variant in [
            Scenario::CleanStop,
            Scenario::TruncatedAfterStopReason,
            Scenario::TruncatedMidGeneration,
            Scenario::ErrorMidGeneration,
            Scenario::ErrorAfterStopReason,
            Scenario::ErrorAfterTerminalEvent,
            Scenario::ErrorBeforeEndSentinel,
            Scenario::CancelMidGeneration,
            Scenario::CancelAfterStopReason,
            Scenario::CancelOnItem,
            Scenario::FragmentedToolName,
            Scenario::ToolCallCleanStop,
            Scenario::ThinkingToolCallCleanStop,
            Scenario::ReasoningCleanStop,
            Scenario::ParallelToolCallCleanStop,
            Scenario::ZeroArgToolCallCleanStop,
        ] {
            match variant {
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::CancelOnItem
                | Scenario::FragmentedToolName
                | Scenario::ToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ReasoningCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ZeroArgToolCallCleanStop => assert!(
                    Scenario::ALL.contains(&variant),
                    "{variant:?} is missing from Scenario::ALL"
                ),
            }
        }
    }

    /// What the fake subject does with the gate it hands back for a
    /// cancellation scenario. Each variant is one way the cancel scenarios can
    /// silently stop testing anything.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Gate {
        /// The server is parked on the gate, still withholding the rest of the
        /// script. The only correct state.
        Parked,
        /// The server ran its script to the end without ever pausing, so the
        /// gate withheld nothing.
        Finished,
        /// No gate at all.
        Absent,
    }

    /// Builds one scenario's substitute event sequence.
    type EventsFn = dyn Fn() -> Vec<Result<ModelEvent, ModelError>> + Send + Sync;

    /// What the fake subject declares as its fixture's `FinishReason`. Both
    /// scenarios below really emit `Stop`, so anything but `Truthful` is a
    /// declaration that contradicts the bytes.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FinishDecl {
        /// `Some(Stop)` everywhere it matters — what the fixtures encode.
        Truthful,
        /// `Some(ToolCalls)` for `CleanStop`.
        WrongOnCleanStop,
        /// `Some(ToolCalls)` for `TruncatedAfterStopReason` — the same lie on
        /// the scenario whose *missing* `Finish` is `classify`'s business
        /// rather than the floor's, so only the reason check can catch it.
        WrongOnTruncation,
        /// `None` for `CleanStop`, which must end with a `Finish`.
        Absent,
        /// `None` for `ErrorAfterTerminalEvent`: end-of-body termination.
        EndOfBody,
        /// `Some(Stop)` for `CancelOnItem`, whose stream must withhold `Finish`.
        WrongOnCancelOnItem,
    }

    /// A `StreamUnderTest` built from in-memory event vectors, so the harness
    /// itself can be tested without a server or a provider.
    ///
    /// `assert_conforms` takes `&self`, so the receiver halves of the gates it
    /// hands out are parked in a `Mutex` to keep them alive for exactly as long
    /// as the subject is.
    struct Subject {
        name: &'static str,
        declines: &'static [(Scenario, &'static str)],
        /// Scenarios this subject reports as `Outcome::Uncaptured`.
        uncaptured: &'static [(Scenario, &'static str)],
        /// Rows for this subject in a test-only `UNCAPTURED` table.
        pinned_uncaptured: &'static [(Scenario, &'static str)],
        gate: Gate,
        /// Whether a cancellation scenario's stream stays open until the token
        /// fires. `false` makes it end on its own, the way an ungated one does.
        holds_open: bool,
        /// Replaces the conforming sequence for one scenario. A constructor
        /// rather than a vector, because `ModelError` is not `Clone`.
        substitute: Option<(Scenario, Box<EventsFn>)>,
        /// This scenario's stream never ends.
        stalls_on: Option<Scenario>,
        /// Declare the opposite of what each scenario requires.
        lies_about_stop_reason: bool,
        /// What this subject claims its `CleanStop` fixture's `FinishReason` is.
        finish_reason: FinishDecl,
        /// What `cancel_trigger` returns.
        trigger: Option<CancelTrigger>,
        /// The stream that this subject serves for `CancelOnItem`.
        cancel_on_item: OnItemShape,
        /// How many `CancelOnItem` streams this subject served.
        on_item_calls: AtomicUsize,
        held: Mutex<Vec<oneshot::Receiver<()>>>,
    }

    /// The stream that the fake subject serves for `CancelOnItem`.
    ///
    /// The stream yields `before`, waits `trigger_delay`, and yields `trigger`
    /// and then `followers`. When `late` is not empty, it waits for longer than
    /// ten times `GATE_QUIESCENCE` and yields `late`. These items are all before the gate.
    /// Then the stream ends (`ends_at_gate`), or it waits for the gate and
    /// yields `after_gate`.
    ///
    /// The stream stops at each item and at each wait when the token has
    /// fired. The one exception: a stream that `leaks` yields its `followers`
    /// with no check. This is the SMA-894 shape.
    #[derive(Clone, Copy)]
    struct OnItemShape {
        /// The items before the trigger.
        before: fn() -> Vec<Item>,
        /// The silence before the trigger.
        trigger_delay: Duration,
        /// The trigger item.
        trigger: fn() -> Item,
        /// The items in the batch of the trigger.
        followers: fn() -> Vec<Item>,
        /// The items that come after a silence, still before the gate.
        late: fn() -> Vec<Item>,
        /// The stream ends where it would wait for the gate.
        ends_at_gate: bool,
        /// The items after the gate.
        after_gate: fn() -> Vec<Item>,
        /// The stream yields `followers` after a cancel.
        leaks: bool,
        /// The second call serves a `TokenDelta` with another text in place
        /// of `before`. `summarise` gives the same text for both runs, so only
        /// a comparison of the full items sees the difference.
        second_call_differs: bool,
        /// The gate of the second call (the cancel run) when it differs from
        /// `gate`.
        cancel_gate: Option<Gate>,
        /// The gate of both runs. Apart from `Subject::gate`, so that a test
        /// of this scenario does not fail an earlier cancel scenario first.
        gate: Gate,
    }

    /// No items.
    fn nothing() -> Vec<Item> {
        Vec::new()
    }

    /// One `TokenDelta`.
    fn one_delta() -> Vec<Item> {
        vec![delta()]
    }

    /// One `Finish` with the reason `Stop`.
    fn one_finish() -> Vec<Item> {
        vec![finish_event(FinishReason::Stop)]
    }

    impl OnItemShape {
        /// The shape of a correct loop: a `Usage` and a `Finish` from one
        /// event, as the bedrock `metadata` event gives them. The stream
        /// stops at the cancel.
        fn conforming() -> Self {
            Self {
                before: one_delta,
                trigger_delay: Duration::ZERO,
                trigger: usage_event,
                followers: one_finish,
                late: nothing,
                ends_at_gate: false,
                after_gate: nothing,
                leaks: false,
                second_call_differs: false,
                cancel_gate: None,
                gate: Gate::Parked,
            }
        }

        /// The conforming shape, but the stream yields `followers` after a
        /// cancel.
        fn leaking(followers: fn() -> Vec<Item>) -> Self {
            Self {
                followers,
                leaks: true,
                ..Self::conforming()
            }
        }
    }

    /// One step of a fake `CancelOnItem` stream.
    enum Step {
        /// Yield the item. With `checked`, end the stream instead when the
        /// token has fired.
        Yield(Item, bool),
        /// Wait, or end the stream when the token fires.
        Wait(Duration),
        /// Wait for the gate, or end the stream when the token fires.
        Gate,
    }

    /// The fake `CancelOnItem` stream that `steps` describe. `released`
    /// resolves when the gate is released. `None` means that nothing holds the
    /// stream at the gate.
    fn on_item_stream(
        steps: VecDeque<Step>,
        cancel: CancellationToken,
        released: Option<oneshot::Receiver<()>>,
    ) -> BoxStream<'static, Item> {
        futures_util::stream::unfold(
            (steps, cancel, released),
            |(mut steps, cancel, mut released)| async move {
                loop {
                    match steps.pop_front()? {
                        Step::Yield(item, checked) => {
                            if checked && cancel.is_cancelled() {
                                return None;
                            }
                            return Some((item, (steps, cancel, released)));
                        }
                        Step::Wait(duration) => {
                            tokio::select! {
                                biased;
                                () = cancel.cancelled() => return None,
                                () = tokio::time::sleep(duration) => {}
                            }
                        }
                        Step::Gate => {
                            let Some(rx) = released.take() else {
                                continue;
                            };
                            tokio::select! {
                                biased;
                                () = cancel.cancelled() => return None,
                                _ = rx => {}
                            }
                        }
                    }
                }
            },
        )
        .boxed()
    }

    /// The pinned decline `openai/chat` has for the thinking scenario.
    const THINKING_DECLINE: (Scenario, &str) = (
        Scenario::ThinkingToolCallCleanStop,
        "the Chat Completions wire carries no reasoning text",
    );

    /// The pinned decline `openai/chat` has for the reasoning scenario.
    const CHAT_REASONING_DECLINE: (Scenario, &str) = (
        Scenario::ReasoningCleanStop,
        "the Chat Completions wire carries no reasoning text",
    );

    /// The declines `bedrock` has in the pinned table.
    const BEDROCK_DECLINES: &[(Scenario, &str)] = &[
        (
            Scenario::FragmentedToolName,
            "name arrives whole in toolUse start",
        ),
        (
            Scenario::CancelAfterStopReason,
            "no observable event between MessageStop and Metadata",
        ),
        (
            Scenario::ErrorBeforeEndSentinel,
            "the wire has no end sentinel after `metadata`",
        ),
    ];

    /// The pinned decline `openai/chat` has for `CancelOnItem`.
    const ON_ITEM_CHAT_DECLINE: (Scenario, &str) = (
        Scenario::CancelOnItem,
        "the API sends one delta field per chunk and usage in its own chunk",
    );

    /// The pinned (scenario, reason) pairs of one subject in one table.
    type Pinned = &'static [(Scenario, &'static str)];

    impl Subject {
        /// A subject that conforms on every scenario it serves, and declines
        /// exactly the pairs that the pinned table gives for `name`. Only the
        /// names the tests use are known.
        fn conforming(name: &'static str) -> Self {
            let declines: Pinned = match name {
                "openai/chat" => &[
                    THINKING_DECLINE,
                    CHAT_REASONING_DECLINE,
                    ON_ITEM_CHAT_DECLINE,
                ],
                "anthropic" => &[
                    (
                        Scenario::FragmentedToolName,
                        "name arrives whole in content_block_start",
                    ),
                    (
                        Scenario::ErrorBeforeEndSentinel,
                        "a cut before `message_stop` is `ErrorAfterStopReason`",
                    ),
                ],
                "bedrock" => BEDROCK_DECLINES,
                other => panic!("the mock subject has no pinned rows for {other:?}"),
            };
            // Only the subjects that serve `CancelOnItem` declare a trigger:
            // one that declines it does not.
            let unserved = declines.iter().any(|(s, _)| *s == Scenario::CancelOnItem);
            let trigger = (!unserved).then_some(CancelTrigger::FirstUsage);
            Self {
                name,
                declines,
                uncaptured: &[],
                pinned_uncaptured: &[],
                gate: Gate::Parked,
                holds_open: true,
                substitute: None,
                stalls_on: None,
                lies_about_stop_reason: false,
                finish_reason: FinishDecl::Truthful,
                trigger,
                cancel_on_item: OnItemShape::conforming(),
                on_item_calls: AtomicUsize::new(0),
                held: Mutex::new(Vec::new()),
            }
        }

        /// Serve the `CancelOnItem` stream of [`OnItemShape`].
        ///
        /// The gate is modelled on `PacedServer`: a spawned task owns the
        /// receiver of the gate and lives on after the stream is dropped. When
        /// the gate is released, the task signals the stream through a second
        /// channel. So `release()` returns `true` after a cancel too, as with
        /// the real server.
        fn serve_on_item(&self, cancel: CancellationToken) -> Outcome {
            let shape = self.cancel_on_item;
            let call = self.on_item_calls.fetch_add(1, Ordering::SeqCst);

            let mut steps: VecDeque<Step> = VecDeque::new();
            let before = if shape.second_call_differs && call == 1 {
                vec![Ok(ModelEvent::TokenDelta {
                    text: "other".into(),
                })]
            } else {
                (shape.before)()
            };
            steps.extend(before.into_iter().map(|i| Step::Yield(i, true)));
            if !shape.trigger_delay.is_zero() {
                steps.push_back(Step::Wait(shape.trigger_delay));
            }
            steps.push_back(Step::Yield((shape.trigger)(), true));
            steps.extend(
                (shape.followers)()
                    .into_iter()
                    .map(|i| Step::Yield(i, !shape.leaks)),
            );
            let late = (shape.late)();
            if !late.is_empty() {
                steps.push_back(Step::Wait(GATE_QUIESCENCE * 10));
                steps.extend(late.into_iter().map(|i| Step::Yield(i, true)));
            }
            if !shape.ends_at_gate {
                steps.push_back(Step::Gate);
                steps.extend(
                    (shape.after_gate)()
                        .into_iter()
                        .map(|i| Step::Yield(i, true)),
                );
            }

            let gate_setting = match shape.cancel_gate {
                Some(cancel_gate) if call == 1 => cancel_gate,
                _ => shape.gate,
            };
            let (gate, released) = match gate_setting {
                Gate::Absent => (None, None),
                Gate::Parked => {
                    let (tx, rx) = oneshot::channel::<()>();
                    let (signal_tx, signal_rx) = oneshot::channel();
                    tokio::spawn(async move {
                        // A dropped handle releases the gate too, as in the
                        // real server.
                        let _ = rx.await;
                        let _ = signal_tx.send(());
                    });
                    (Some(GateHandle { tx }), Some(signal_rx))
                }
                // The server already ran to the end: nothing holds the
                // stream, and the receiver is gone.
                Gate::Finished => {
                    let (tx, _rx) = oneshot::channel();
                    (Some(GateHandle { tx }), None)
                }
            };
            Outcome::Served {
                stream: on_item_stream(steps, cancel, released),
                gate,
            }
        }

        /// The events this subject emits for `scenario`.
        fn events(&self, scenario: Scenario) -> Vec<Result<ModelEvent, ModelError>> {
            match &self.substitute {
                Some((s, build)) if *s == scenario => build(),
                _ => conforming(scenario),
            }
        }
    }

    /// A stream of `events`, optionally staying open afterwards.
    fn stream_of(
        events: Vec<Result<ModelEvent, ModelError>>,
        open_until: Option<CancellationToken>,
        forever: bool,
    ) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
        let head = futures_util::stream::iter(events);
        if forever {
            return head.chain(futures_util::stream::pending()).boxed();
        }
        match open_until {
            None => head.boxed(),
            Some(cancel) => head
                .chain(
                    futures_util::stream::once(async move { cancel.cancelled().await })
                        .filter_map(|()| std::future::ready(None)),
                )
                .boxed(),
        }
    }

    #[async_trait::async_trait]
    impl StreamUnderTest for Subject {
        fn name(&self) -> &'static str {
            self.name
        }

        fn encodes_stop_reason(&self, scenario: Scenario) -> bool {
            scenario.expects_stop_reason() != self.lies_about_stop_reason
        }

        fn fixture_tool_name(&self) -> &'static str {
            TOOL_NAME
        }

        /// Mirrors what `fakes::conforming` emits: `ToolCalls` for the tool
        /// scenarios, `Stop` for the others that end with a `Finish`.
        fn fixture_finish_reason(&self, scenario: Scenario) -> Option<FinishReason> {
            match scenario {
                Scenario::CleanStop => match self.finish_reason {
                    FinishDecl::WrongOnCleanStop => Some(FinishReason::ToolCalls),
                    FinishDecl::Absent => None,
                    _ => Some(FinishReason::Stop),
                },
                Scenario::TruncatedAfterStopReason => match self.finish_reason {
                    FinishDecl::WrongOnTruncation => Some(FinishReason::ToolCalls),
                    _ => Some(FinishReason::Stop),
                },
                Scenario::ToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop
                | Scenario::ReasoningCleanStop
                | Scenario::ParallelToolCallCleanStop
                | Scenario::ZeroArgToolCallCleanStop => Some(FinishReason::ToolCalls),
                Scenario::ErrorAfterTerminalEvent => match self.finish_reason {
                    FinishDecl::EndOfBody => None,
                    FinishDecl::Truthful
                    | FinishDecl::WrongOnCleanStop
                    | FinishDecl::WrongOnTruncation
                    | FinishDecl::Absent
                    | FinishDecl::WrongOnCancelOnItem => Some(FinishReason::Stop),
                },
                Scenario::ErrorBeforeEndSentinel => Some(FinishReason::Stop),
                Scenario::CancelOnItem => match self.finish_reason {
                    FinishDecl::WrongOnCancelOnItem => Some(FinishReason::Stop),
                    _ => None,
                },
                Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::FragmentedToolName => None,
            }
        }

        /// Mirrors the calls that `fakes::conforming` emits.
        fn fixture_calls(&self, scenario: Scenario) -> &'static [ExpectedCall] {
            match scenario {
                Scenario::ReasoningCleanStop => REASONING_CALLS,
                Scenario::ParallelToolCallCleanStop => PARALLEL_CALLS,
                Scenario::ZeroArgToolCallCleanStop => ZERO_ARG_CALLS,
                Scenario::CleanStop
                | Scenario::TruncatedAfterStopReason
                | Scenario::TruncatedMidGeneration
                | Scenario::ErrorMidGeneration
                | Scenario::ErrorAfterStopReason
                | Scenario::ErrorAfterTerminalEvent
                | Scenario::ErrorBeforeEndSentinel
                | Scenario::CancelMidGeneration
                | Scenario::CancelAfterStopReason
                | Scenario::CancelOnItem
                | Scenario::FragmentedToolName
                | Scenario::ToolCallCleanStop
                | Scenario::ThinkingToolCallCleanStop => &[],
            }
        }

        fn cancel_trigger(&self) -> Option<CancelTrigger> {
            self.trigger
        }

        fn fixture_channel_order(&self, scenario: Scenario) -> Option<&'static [Channel]> {
            (scenario == Scenario::ReasoningCleanStop).then_some(&[
                Channel::Reasoning,
                Channel::Text,
                Channel::Tool,
            ]
                as &'static [Channel])
        }

        async fn stream(&self, scenario: Scenario, cancel: CancellationToken) -> Outcome {
            if let Some((_, reason)) = self.declines.iter().find(|(s, _)| *s == scenario) {
                return Outcome::Declined(reason);
            }
            if let Some((_, reason)) = self.uncaptured.iter().find(|(s, _)| *s == scenario) {
                return Outcome::Uncaptured(reason);
            }

            if scenario == Scenario::CancelOnItem {
                return self.serve_on_item(cancel);
            }

            let events = self.events(scenario);
            let stalls = self.stalls_on == Some(scenario);

            if !is_cancel_scenario(scenario) {
                return Outcome::Served {
                    stream: stream_of(events, None, stalls),
                    gate: None,
                };
            }

            let open_until = self.holds_open.then_some(cancel);
            let stream = stream_of(events, open_until, stalls);
            let gate = match self.gate {
                Gate::Absent => None,
                Gate::Parked => {
                    let (tx, rx) = oneshot::channel();
                    self.held
                        .lock()
                        .expect("gate-receiver mutex should not be poisoned")
                        .push(rx);
                    Some(GateHandle { tx })
                }
                Gate::Finished => {
                    let (tx, _rx) = oneshot::channel();
                    Some(GateHandle { tx })
                }
            };
            Outcome::Served { stream, gate }
        }
    }

    /// The baseline: a subject that does everything right passes, so every
    /// rejection below is caused by the one thing that test changes.
    #[tokio::test]
    async fn a_conforming_subject_passes() {
        assert_conforms(&Subject::conforming("openai/chat")).await;
    }

    /// A cancellation scenario served without a gate has nothing withheld, so
    /// the whole script is already on the wire and cancellation cannot truncate
    /// it. That must fail rather than pass quietly.
    #[tokio::test]
    #[should_panic(expected = "served without a gate")]
    async fn a_cancellation_scenario_without_a_gate_fails() {
        let subject = Subject {
            gate: Gate::Absent,
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// A cancellation scenario whose stream ends by itself never reached the
    /// cancellation at all.
    #[tokio::test]
    #[should_panic(expected = "ended on its own before cancellation")]
    async fn a_cancellation_scenario_that_ends_on_its_own_fails() {
        let subject = Subject {
            holds_open: false,
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// The degradation the gate exists to prevent: the server ran its script to
    /// the end, so cancellation truncated nothing even though it fired.
    #[tokio::test]
    #[should_panic(expected = "already run its script to the end")]
    async fn a_cancellation_scenario_whose_server_finished_its_script_fails() {
        let subject = Subject {
            gate: Gate::Finished,
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// The vacuous pass §7.1 exists to catch: a stream that emits nothing
    /// satisfies every ordering assertion.
    #[tokio::test]
    #[should_panic(expected = "no TokenDelta")]
    async fn a_stream_that_emits_nothing_fails_its_floor() {
        let subject = Subject {
            substitute: Some((Scenario::CleanStop, Box::new(Vec::new))),
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// A tool scenario that emits a tool call under a different name than the
    /// subject declares was served the wrong fixture.
    #[tokio::test]
    #[should_panic(expected = "carried the tool name this subject declares")]
    async fn a_tool_call_under_the_wrong_name_fails_its_floor() {
        let renamed = || {
            vec![Ok(ModelEvent::ToolCallDelta {
                call_id: "c1".into(),
                name: Some("get_wether".into()),
                args_delta: "{}".into(),
            })]
        };
        let subject = Subject {
            substitute: Some((Scenario::FragmentedToolName, Box::new(renamed))),
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// The thinking scenario exists so that assertion 8 runs against a
    /// call-scoped `ProviderData`. A stream with none passes assertion 8 with
    /// no evidence, so the floor must reject it.
    #[tokio::test]
    #[should_panic(expected = "no call-scoped ProviderData")]
    async fn a_thinking_scenario_without_call_scoped_provider_data_fails_its_floor() {
        let no_provider_data = || {
            vec![Ok(ModelEvent::ToolCallDelta {
                call_id: "c1".into(),
                name: Some(TOOL_NAME.into()),
                args_delta: "{}".into(),
            })]
        };
        let subject = Subject {
            declines: &[(
                Scenario::FragmentedToolName,
                "name arrives whole in content_block_start",
            )],
            substitute: Some((
                Scenario::ThinkingToolCallCleanStop,
                Box::new(no_provider_data),
            )),
            ..Subject::conforming("anthropic")
        };
        assert_conforms(&subject).await;
    }

    /// The floors must not swallow a violation `classify` can name precisely:
    /// two name-bearing deltas is the SMA-550 shape, and it has to be reported
    /// as `ToolNameNotExactlyOnce`, not as insufficient evidence.
    #[tokio::test]
    #[should_panic(expected = "ToolNameNotExactlyOnce")]
    async fn two_named_deltas_are_classified_not_floored() {
        let twice = || {
            vec![
                Ok(ModelEvent::ToolCallDelta {
                    call_id: "c1".into(),
                    name: Some(TOOL_NAME.into()),
                    args_delta: "{".into(),
                }),
                Ok(ModelEvent::ToolCallDelta {
                    call_id: "c1".into(),
                    name: Some(TOOL_NAME.into()),
                    args_delta: "}".into(),
                }),
            ]
        };
        let subject = Subject {
            substitute: Some((Scenario::FragmentedToolName, Box::new(twice))),
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// A stream that never terminates is a real bug, and it must fail the suite
    /// rather than hang it. Time is paused, so the ten-second bound elapses as
    /// soon as the runtime goes idle.
    #[tokio::test(start_paused = true)]
    #[should_panic(expected = "Timeout")]
    async fn a_stream_that_never_ends_fails_with_a_timeout() {
        let subject = Subject {
            stalls_on: Some(Scenario::CleanStop),
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// The S5b-degrades-into-S5a path, which no other guard catches. A gate
    /// placed one chunk too early withholds the stop-reason chunk *and* the
    /// usage chunk after it, so the stream carries only text: the gate is
    /// present, cancellation fires, the server is parked, and every other check
    /// passes — while the case this scenario exists for, a driver flushing a
    /// buffered stop reason on cancel, was never reachable.
    #[tokio::test]
    #[should_panic(expected = "no Usage")]
    async fn a_cancel_after_stop_reason_that_never_saw_usage_fails_its_floor() {
        let before_the_stop_reason = || {
            vec![Ok(ModelEvent::TokenDelta {
                text: "hi".to_owned(),
            })]
        };
        let subject = Subject {
            substitute: Some((
                Scenario::CancelAfterStopReason,
                Box::new(before_the_stop_reason),
            )),
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// Spec §7.1: the single `Finish` must carry the `FinishReason` the fixture
    /// declares. A stream that terminates with the wrong reason is serving
    /// bytes other than the ones the subject claims — which a
    /// variant-only check (`matches!(.., Finish { .. })`) would wave through.
    #[tokio::test]
    #[should_panic(expected = "FinishReasonMismatch { expected: ToolCalls, observed: Stop }")]
    async fn a_finish_carrying_the_wrong_reason_fails_its_floor() {
        let subject = Subject {
            finish_reason: FinishDecl::WrongOnCleanStop,
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// The same check on `TruncatedAfterStopReason`. Assertion 3 forces a
    /// `Finish` there, and its reason is exactly as forgeable as a clean stop's
    /// — but the floor treats that scenario differently (a *missing* `Finish`
    /// is `classify`'s `MissingFinish`), so it needs its own test or the
    /// scenario can be dropped from the reason check with the suite still
    /// green.
    #[tokio::test]
    #[should_panic(expected = "TruncatedAfterStopReason — FinishReasonMismatch")]
    async fn a_truncation_finish_carrying_the_wrong_reason_fails_its_floor() {
        let subject = Subject {
            finish_reason: FinishDecl::WrongOnTruncation,
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// Declaring no `FinishReason` for a scenario that must end with a `Finish`
    /// would turn the check above into a no-op, so it is itself a failure.
    #[tokio::test]
    #[should_panic(expected = "declares no FinishReason")]
    async fn no_declared_finish_reason_for_a_clean_stop_fails() {
        let subject = Subject {
            finish_reason: FinishDecl::Absent,
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// A subject whose declaration contradicts the scenario would have
    /// assertions 3 and 4 checked against the wrong condition.
    #[tokio::test]
    #[should_panic(expected = "StopReasonDeclarationMismatch")]
    async fn a_subject_that_misdeclares_its_stop_reason_fails() {
        let subject = Subject {
            lies_about_stop_reason: true,
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// Direction one of the pinned decline set: a decline that is not in the
    /// table is the escape hatch the pinning exists to close.
    #[tokio::test]
    #[should_panic(expected = "unexpected decline of CleanStop")]
    async fn an_unpinned_decline_fails() {
        let subject = Subject {
            declines: &[
                (Scenario::CleanStop, "did not feel like it"),
                THINKING_DECLINE,
                CHAT_REASONING_DECLINE,
                ON_ITEM_CHAT_DECLINE,
            ],
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// Direction two, which matters just as much: a pinned decline that stopped
    /// happening means the table is now lying about the provider. `bedrock`
    /// pins both `FragmentedToolName` and `CancelAfterStopReason`; this subject
    /// serves the second.
    #[tokio::test]
    #[should_panic(expected = "CancelAfterStopReason is pinned as declined")]
    async fn a_pinned_decline_that_stopped_happening_fails() {
        let subject = Subject {
            declines: &[(
                Scenario::FragmentedToolName,
                "name arrives whole in toolUse start",
            )],
            ..Subject::conforming("bedrock")
        };
        assert_conforms(&subject).await;
    }

    /// The reason string is pinned too, so a subject cannot keep the row and
    /// quietly change what it claims.
    #[tokio::test]
    #[should_panic(expected = "drifted")]
    async fn a_drifted_decline_reason_fails() {
        let subject = Subject {
            declines: &[
                (Scenario::FragmentedToolName, "some other excuse"),
                (
                    Scenario::CancelAfterStopReason,
                    "no observable event between MessageStop and Metadata",
                ),
            ],
            ..Subject::conforming("bedrock")
        };
        assert_conforms(&subject).await;
    }

    /// Run `assert_conforms_with` against the real `DECLINED` table and a
    /// test-only `UNCAPTURED` table built from the subject's `pinned_uncaptured`.
    async fn conforms_with_pinned(subject: &Subject) {
        let rows: Vec<(&str, Scenario, &str, &str)> = subject
            .pinned_uncaptured
            .iter()
            .map(|(sc, r)| (subject.name, *sc, *r, "SMA-1"))
            .collect();
        assert_conforms_with(
            subject,
            DECLINED,
            &rows,
            END_OF_BODY_TERMINATION,
            KNOWN_GAPS,
        )
        .await;
    }

    /// An uncaptured pair that no row pins is an escape hatch.
    #[tokio::test]
    #[should_panic(expected = "unexpected uncaptured")]
    async fn an_unpinned_uncaptured_pair_fails() {
        let subject = Subject {
            uncaptured: &[(Scenario::CleanStop, "no capture yet")],
            ..Subject::conforming("openai/chat")
        };
        conforms_with_pinned(&subject).await;
    }

    /// A pinned uncaptured row that the subject now serves is stale.
    #[tokio::test]
    #[should_panic(expected = "is pinned as uncaptured")]
    async fn a_pinned_uncaptured_pair_that_stopped_happening_fails() {
        let subject = Subject {
            pinned_uncaptured: &[(Scenario::CleanStop, "no capture yet")],
            ..Subject::conforming("openai/chat")
        };
        conforms_with_pinned(&subject).await;
    }

    /// The uncaptured reason is pinned too.
    #[tokio::test]
    #[should_panic(expected = "drifted")]
    async fn a_drifted_uncaptured_reason_fails() {
        let subject = Subject {
            uncaptured: &[(Scenario::CleanStop, "another reason")],
            pinned_uncaptured: &[(Scenario::CleanStop, "no capture yet")],
            ..Subject::conforming("openai/chat")
        };
        conforms_with_pinned(&subject).await;
    }

    /// The two outcomes are not interchangeable: a pair that `DECLINED` lists
    /// cannot be reported as uncaptured.
    #[tokio::test]
    #[should_panic(expected = "unexpected uncaptured")]
    async fn an_uncaptured_outcome_for_a_declined_pair_fails() {
        let subject = Subject {
            declines: &[CHAT_REASONING_DECLINE, ON_ITEM_CHAT_DECLINE],
            uncaptured: &[THINKING_DECLINE],
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// A clean script that errors is not a clean script. Without this floor a
    /// stray `Err` in a non-error scenario would be read by `classify` as an
    /// error-scenario shape.
    #[test]
    fn an_err_outside_the_error_scenarios_fails_its_floor() {
        let mut events = conforming(Scenario::CleanStop);
        let at = events
            .iter()
            .position(|e| matches!(e, Ok(ModelEvent::Finish { .. })))
            .expect("the conforming CleanStop ends with a Finish");
        events.insert(at, Err(ModelError::Unavailable));
        let violation = crate::floor_violation(
            Scenario::CleanStop,
            &events,
            TOOL_NAME,
            Some(FinishReason::Stop),
            None,
            &[],
        );
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains("an Err outside an error scenario"), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// Every `CleanStop` script carries usage, so a stream without a `Usage`
    /// did not serve the scenario's bytes.
    #[test]
    fn a_clean_stop_without_usage_fails_its_floor() {
        let mut events = conforming(Scenario::CleanStop);
        events.retain(|e| !matches!(e, Ok(ModelEvent::Usage { .. })));
        let violation = crate::floor_violation(
            Scenario::CleanStop,
            &events,
            TOOL_NAME,
            Some(FinishReason::Stop),
            None,
            &[],
        );
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains("no Usage in CleanStop"), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// The floor result for `ErrorAfterTerminalEvent` on `events`.
    fn terminal_floor(
        events: &[Result<ModelEvent, ModelError>],
        finish_reason: Option<FinishReason>,
    ) -> Option<Violation> {
        crate::floor_violation(
            Scenario::ErrorAfterTerminalEvent,
            events,
            TOOL_NAME,
            finish_reason,
            None,
            &[],
        )
    }

    fn delta() -> Result<ModelEvent, ModelError> {
        Ok(ModelEvent::TokenDelta { text: "hi".into() })
    }

    fn usage_event() -> Result<ModelEvent, ModelError> {
        Ok(ModelEvent::Usage {
            input_tokens: 7,
            output_tokens: 3,
            cached_input_tokens: None,
            cache_creation_input_tokens: None,
            reasoning_tokens: None,
        })
    }

    fn finish_event(reason: FinishReason) -> Result<ModelEvent, ModelError> {
        Ok(ModelEvent::Finish { reason })
    }

    /// Assert that `violation` is an `InsufficientEvidence` with `needle` in
    /// its text.
    fn assert_insufficient(violation: Option<Violation>, needle: &str) {
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains(needle), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// In-band termination: a complete turn and no `Err` is the good shape.
    #[test]
    fn terminal_event_in_band_complete_turn_passes_its_floor() {
        let events = vec![delta(), usage_event(), finish_event(FinishReason::Stop)];
        assert_eq!(terminal_floor(&events, Some(FinishReason::Stop)), None);
    }

    /// The SMA-891/892 shape passes the floor, so `classify` names it.
    #[test]
    fn terminal_event_in_band_err_after_finish_reaches_classify() {
        let events = vec![
            delta(),
            usage_event(),
            finish_event(FinishReason::Stop),
            Err(ModelError::Unavailable),
        ];
        assert_eq!(terminal_floor(&events, Some(FinishReason::Stop)), None);
        assert_eq!(
            classify(&events, Scenario::ErrorAfterTerminalEvent, false),
            Some(Violation::EventAfterFinish)
        );
    }

    /// An `Err` after `Finish` keeps its `classify` name even when the stream
    /// also has no `Usage`: the no-Usage floor must not hide it.
    #[test]
    fn terminal_event_in_band_err_after_finish_without_usage_reaches_classify() {
        let events = vec![
            delta(),
            finish_event(FinishReason::Stop),
            Err(ModelError::Unavailable),
        ];
        assert_eq!(terminal_floor(&events, Some(FinishReason::Stop)), None);
        assert_eq!(
            classify(&events, Scenario::ErrorAfterTerminalEvent, false),
            Some(Violation::EventAfterFinish)
        );
    }

    /// An in-band subject that lost its `Finish` to the cut fails.
    #[test]
    fn terminal_event_in_band_without_finish_fails() {
        let events = vec![delta(), usage_event(), Err(ModelError::Unavailable)];
        assert_eq!(
            terminal_floor(&events, Some(FinishReason::Stop)),
            Some(Violation::NoFinishAtTerminalEvent)
        );
    }

    /// The script carries usage, so a stream with none served other bytes.
    #[test]
    fn terminal_event_in_band_without_usage_fails() {
        let events = vec![delta(), finish_event(FinishReason::Stop)];
        assert_insufficient(
            terminal_floor(&events, Some(FinishReason::Stop)),
            "no Usage",
        );
    }

    /// The `Finish` carries the declared reason.
    #[test]
    fn terminal_event_in_band_wrong_reason_fails() {
        let events = vec![
            delta(),
            usage_event(),
            finish_event(FinishReason::ToolCalls),
        ];
        assert_eq!(
            terminal_floor(&events, Some(FinishReason::Stop)),
            Some(Violation::FinishReasonMismatch {
                expected: FinishReason::Stop,
                observed: FinishReason::ToolCalls,
            })
        );
    }

    /// End-of-body termination: an `Err` and no `Finish` is the good shape.
    #[test]
    fn terminal_event_end_of_body_err_without_finish_passes_its_floor() {
        let events = vec![delta(), usage_event(), Err(ModelError::Unavailable)];
        assert_eq!(terminal_floor(&events, None), None);
    }

    /// End-of-body termination: a clean end means the cut was not read.
    #[test]
    fn terminal_event_end_of_body_clean_end_fails() {
        let events = vec![delta(), usage_event()];
        assert_insufficient(
            terminal_floor(&events, None),
            "read as a clean end-of-stream",
        );
    }

    /// End-of-body termination: a `Finish` with no `Err` means the table is
    /// stale.
    #[test]
    fn terminal_event_end_of_body_with_finish_names_the_table() {
        let events = vec![delta(), usage_event(), finish_event(FinishReason::Stop)];
        assert_insufficient(terminal_floor(&events, None), "END_OF_BODY_TERMINATION");
    }

    /// End-of-body termination: `[.., Finish, Err]` is left to `classify`.
    #[test]
    fn terminal_event_end_of_body_err_after_finish_reaches_classify() {
        let events = vec![
            delta(),
            usage_event(),
            finish_event(FinishReason::Stop),
            Err(ModelError::Unavailable),
        ];
        assert_eq!(terminal_floor(&events, None), None);
        assert_eq!(
            classify(&events, Scenario::ErrorAfterTerminalEvent, false),
            Some(Violation::EventAfterFinish)
        );
    }

    /// The floor result for `ErrorBeforeEndSentinel` on `events`.
    fn sentinel_floor(
        events: &[Result<ModelEvent, ModelError>],
        finish_reason: Option<FinishReason>,
    ) -> Option<Violation> {
        crate::floor_violation(
            Scenario::ErrorBeforeEndSentinel,
            events,
            TOOL_NAME,
            finish_reason,
            None,
            &[],
        )
    }

    /// A complete turn and no `Err` is the good shape.
    #[test]
    fn end_sentinel_cut_complete_turn_passes_its_floor() {
        let events = vec![delta(), usage_event(), finish_event(FinishReason::Stop)];
        assert_eq!(sentinel_floor(&events, Some(FinishReason::Stop)), None);
    }

    /// A subject that lost its `Finish` to the cut fails.
    #[test]
    fn end_sentinel_cut_without_finish_fails() {
        let events = vec![delta(), usage_event(), Err(ModelError::Unavailable)];
        assert_eq!(
            sentinel_floor(&events, Some(FinishReason::Stop)),
            Some(Violation::NoFinishAtTerminalEvent)
        );
    }

    /// The script carries usage, so a stream with none served other bytes.
    #[test]
    fn end_sentinel_cut_without_usage_fails() {
        let events = vec![delta(), finish_event(FinishReason::Stop)];
        assert_insufficient(
            sentinel_floor(&events, Some(FinishReason::Stop)),
            "no Usage",
        );
    }

    /// The `Finish` carries the declared reason.
    #[test]
    fn end_sentinel_cut_wrong_reason_fails() {
        let events = vec![
            delta(),
            usage_event(),
            finish_event(FinishReason::ToolCalls),
        ];
        assert_eq!(
            sentinel_floor(&events, Some(FinishReason::Stop)),
            Some(Violation::FinishReasonMismatch {
                expected: FinishReason::Stop,
                observed: FinishReason::ToolCalls,
            })
        );
    }

    /// An `Err` after `Finish` passes the floor, so `classify` names it.
    #[test]
    fn end_sentinel_cut_err_after_finish_reaches_classify() {
        let events = vec![
            delta(),
            usage_event(),
            finish_event(FinishReason::Stop),
            Err(ModelError::Unavailable),
        ];
        assert_eq!(sentinel_floor(&events, Some(FinishReason::Stop)), None);
        assert_eq!(
            classify(&events, Scenario::ErrorBeforeEndSentinel, false),
            Some(Violation::EventAfterFinish)
        );
    }

    /// `None` never selects end-of-body termination for this scenario.
    #[test]
    fn end_sentinel_cut_without_a_declared_reason_always_fails() {
        let events = vec![delta(), usage_event(), Err(ModelError::Unavailable)];
        assert_insufficient(
            sentinel_floor(&events, None),
            "ErrorBeforeEndSentinel needs a declared FinishReason",
        );
    }

    /// The generic "Err outside an error scenario" floor still fires for
    /// `CleanStop`.
    #[test]
    fn an_err_after_finish_in_clean_stop_still_fails_its_floor() {
        let events = vec![
            delta(),
            usage_event(),
            finish_event(FinishReason::Stop),
            Err(ModelError::Unavailable),
        ];
        let violation = crate::floor_violation(
            Scenario::CleanStop,
            &events,
            TOOL_NAME,
            Some(FinishReason::Stop),
            None,
            &[],
        );
        assert_insufficient(violation, "an Err outside an error scenario");
    }

    /// The SMA-891/892 shape through the harness is classified, not floored.
    #[tokio::test]
    #[should_panic(expected = "ErrorAfterTerminalEvent — EventAfterFinish")]
    async fn an_err_after_the_terminal_event_is_classified_not_floored() {
        let after_finish = || {
            vec![
                delta(),
                usage_event(),
                finish_event(FinishReason::Stop),
                Err(ModelError::Unavailable),
            ]
        };
        let subject = Subject {
            substitute: Some((Scenario::ErrorAfterTerminalEvent, Box::new(after_finish))),
            ..Subject::conforming("anthropic")
        };
        assert_conforms(&subject).await;
    }

    /// A subject that declares end-of-body termination needs a reviewed row.
    #[tokio::test]
    #[should_panic(expected = "but has no row in END_OF_BODY_TERMINATION")]
    async fn an_unpinned_end_of_body_declaration_fails() {
        let cut = || vec![delta(), usage_event(), Err(ModelError::Unavailable)];
        let subject = Subject {
            finish_reason: FinishDecl::EndOfBody,
            substitute: Some((Scenario::ErrorAfterTerminalEvent, Box::new(cut))),
            ..Subject::conforming("openai/chat")
        };
        assert_conforms_with(&subject, DECLINED, &[], &[], KNOWN_GAPS).await;
    }

    /// A pinned row for a subject that has in-band termination is stale.
    #[tokio::test]
    #[should_panic(expected = "has a row in END_OF_BODY_TERMINATION but declares a FinishReason")]
    async fn a_stale_end_of_body_row_fails() {
        let subject = Subject::conforming("openai/chat");
        assert_conforms_with(
            &subject,
            DECLINED,
            &[],
            &[("openai/chat", "the end of the body is the terminator")],
            KNOWN_GAPS,
        )
        .await;
    }

    /// A row for a subject that declined the scenario is stale too. The check
    /// after the loop catches it, because the loop never saw a declaration.
    #[tokio::test]
    #[should_panic(expected = "has a row in END_OF_BODY_TERMINATION but did not serve")]
    async fn an_end_of_body_row_for_a_declined_scenario_fails() {
        const DECLINE_REASON: &str = "the scenario serves no terminal event";
        let subject = Subject {
            declines: &[
                THINKING_DECLINE,
                CHAT_REASONING_DECLINE,
                ON_ITEM_CHAT_DECLINE,
                (Scenario::ErrorAfterTerminalEvent, DECLINE_REASON),
            ],
            ..Subject::conforming("openai/chat")
        };
        let mut declined = DECLINED.to_vec();
        declined.push((
            "openai/chat",
            Scenario::ErrorAfterTerminalEvent,
            DECLINE_REASON,
        ));
        assert_conforms_with(
            &subject,
            &declined,
            &[],
            &[("openai/chat", "the end of the body is the terminator")],
            KNOWN_GAPS,
        )
        .await;
    }

    /// An in-band subject that declares no `FinishReason` by mistake gets the
    /// table diagnosis, not the floor's claim that the subject is pinned.
    #[tokio::test]
    #[should_panic(expected = "but has no row in END_OF_BODY_TERMINATION")]
    async fn a_mistaken_end_of_body_declaration_is_reported_before_the_floor() {
        let in_band = || vec![delta(), usage_event(), finish_event(FinishReason::Stop)];
        let subject = Subject {
            finish_reason: FinishDecl::EndOfBody,
            substitute: Some((Scenario::ErrorAfterTerminalEvent, Box::new(in_band))),
            ..Subject::conforming("openai/chat")
        };
        assert_conforms_with(&subject, DECLINED, &[], &[], KNOWN_GAPS).await;
    }

    /// The call that the conforming reasoning sequence carries.
    const REASONING_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: TOOL_NAME,
        args: "{\"city\":\"Berlin\"}",
    }];

    /// The declared run order of the conforming reasoning sequence.
    const REASONING_ORDER: &[Channel] = &[Channel::Reasoning, Channel::Text, Channel::Tool];

    /// A reasoning run that arrives after the text run is not the wire order
    /// that the fixture declares.
    #[test]
    fn a_reasoning_run_after_the_text_run_fails() {
        let mut events = conforming(Scenario::ReasoningCleanStop);
        let reasoning = events
            .iter()
            .position(|e| matches!(e, Ok(ModelEvent::ReasoningDelta { .. })))
            .expect("the conforming ReasoningCleanStop has a ReasoningDelta");
        let moved = events.remove(reasoning);
        let text = events
            .iter()
            .position(|e| matches!(e, Ok(ModelEvent::TokenDelta { .. })))
            .expect("the conforming ReasoningCleanStop has a TokenDelta");
        events.insert(text + 1, moved);
        let violation = crate::floor_violation(
            Scenario::ReasoningCleanStop,
            &events,
            TOOL_NAME,
            Some(FinishReason::ToolCalls),
            Some(REASONING_ORDER),
            REASONING_CALLS,
        );
        assert_eq!(
            violation,
            Some(Violation::ChannelOrderMismatch {
                expected: vec![Channel::Reasoning, Channel::Text, Channel::Tool],
                observed: vec![Channel::Text, Channel::Reasoning, Channel::Tool],
            })
        );
    }

    /// A reasoning scenario without a `ReasoningDelta` did not serve
    /// reasoning at all.
    #[test]
    fn a_reasoning_scenario_without_reasoning_fails() {
        let mut events = conforming(Scenario::ReasoningCleanStop);
        events.retain(|e| !matches!(e, Ok(ModelEvent::ReasoningDelta { .. })));
        let violation = crate::floor_violation(
            Scenario::ReasoningCleanStop,
            &events,
            TOOL_NAME,
            Some(FinishReason::ToolCalls),
            Some(REASONING_ORDER),
            REASONING_CALLS,
        );
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains("no ReasoningDelta"), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// Without a declared order the channel-order check has nothing to
    /// compare, so it would pass with no evidence.
    #[test]
    fn a_reasoning_scenario_without_a_declared_order_fails() {
        let violation = crate::floor_violation(
            Scenario::ReasoningCleanStop,
            &conforming(Scenario::ReasoningCleanStop),
            TOOL_NAME,
            Some(FinishReason::ToolCalls),
            None,
            REASONING_CALLS,
        );
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains("declares no channel order"), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// A reasoning scenario without declared calls compares nothing.
    #[test]
    fn a_reasoning_scenario_without_declared_calls_fails() {
        let violation = crate::floor_violation(
            Scenario::ReasoningCleanStop,
            &conforming(Scenario::ReasoningCleanStop),
            TOOL_NAME,
            Some(FinishReason::ToolCalls),
            Some(REASONING_ORDER),
            &[],
        );
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains("declares no calls"), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// The error floor reports only a missing `Err`. A second `Err` is left to
    /// assertion 9, so the floor does not mask its `EventAfterError` diagnosis.
    #[test]
    fn a_second_err_in_an_error_scenario_passes_the_floor() {
        let events = vec![
            Ok(ModelEvent::TokenDelta {
                text: "hi".to_owned(),
            }),
            Err(ModelError::Unavailable),
            Err(ModelError::Unavailable),
        ];
        let violation = crate::floor_violation(
            Scenario::ErrorMidGeneration,
            &events,
            TOOL_NAME,
            None,
            None,
            &[],
        );
        assert_eq!(violation, None);
    }

    /// The calls that the conforming parallel sequence carries, in order.
    const PARALLEL_CALLS: &[ExpectedCall] = &[
        ExpectedCall {
            name: TOOL_NAME,
            args: "{\"city\":\"Berlin\"}",
        },
        ExpectedCall {
            name: TOOL_NAME,
            args: "{\"city\":\"Rome\"}",
        },
    ];

    /// The one call that the conforming zero-argument sequence carries.
    const ZERO_ARG_CALLS: &[ExpectedCall] = &[ExpectedCall {
        name: crate::fakes::ZERO_ARG_TOOL_NAME,
        args: "{}",
    }];

    /// The `args_delta` of the delta for `call_id`, replaced by `args`.
    fn set_args(events: &mut [Result<ModelEvent, ModelError>], call_id: &str, args: &str) {
        for event in events.iter_mut() {
            if let Ok(ModelEvent::ToolCallDelta {
                call_id: id,
                args_delta,
                ..
            }) = event
            {
                if id == call_id {
                    *args_delta = args.to_owned();
                }
            }
        }
    }

    /// Two calls with the same name and swapped arguments are not the calls
    /// that the fixture declares.
    #[test]
    fn swapped_parallel_arguments_fail() {
        let mut events = conforming(Scenario::ParallelToolCallCleanStop);
        set_args(&mut events, "c1", "{\"city\":\"Rome\"}");
        set_args(&mut events, "c2", "{\"city\":\"Berlin\"}");
        let violation = crate::floor_violation(
            Scenario::ParallelToolCallCleanStop,
            &events,
            TOOL_NAME,
            Some(FinishReason::ToolCalls),
            None,
            PARALLEL_CALLS,
        );
        assert_eq!(
            violation,
            Some(Violation::ToolCallsMismatch {
                expected: vec![
                    (
                        TOOL_NAME.to_owned(),
                        serde_json::json!({ "city": "Berlin" })
                    ),
                    (TOOL_NAME.to_owned(), serde_json::json!({ "city": "Rome" })),
                ],
                observed: vec![
                    (TOOL_NAME.to_owned(), serde_json::json!({ "city": "Rome" })),
                    (
                        TOOL_NAME.to_owned(),
                        serde_json::json!({ "city": "Berlin" })
                    ),
                ],
            })
        );
    }

    /// A zero-argument fixture whose delta carries real arguments is not the
    /// fixture that the scenario describes.
    #[test]
    fn a_zero_arg_fixture_with_real_arguments_fails() {
        let mut events = conforming(Scenario::ZeroArgToolCallCleanStop);
        set_args(&mut events, "c1", "{\"tz\":\"UTC\"}");
        let violation = crate::floor_violation(
            Scenario::ZeroArgToolCallCleanStop,
            &events,
            crate::fakes::ZERO_ARG_TOOL_NAME,
            Some(FinishReason::ToolCalls),
            None,
            ZERO_ARG_CALLS,
        );
        assert_eq!(
            violation,
            Some(Violation::ToolCallsMismatch {
                expected: vec![(
                    crate::fakes::ZERO_ARG_TOOL_NAME.to_owned(),
                    serde_json::json!({})
                )],
                observed: vec![(
                    crate::fakes::ZERO_ARG_TOOL_NAME.to_owned(),
                    serde_json::json!({ "tz": "UTC" })
                )],
            })
        );
    }

    /// A blank `args_delta` is the same call as a declared `{}`: a provider
    /// that sends no argument text for a zero-argument tool conforms.
    #[test]
    fn blank_args_match_a_declared_empty_object() {
        let mut events = conforming(Scenario::ZeroArgToolCallCleanStop);
        set_args(&mut events, "c1", "");
        let violation = crate::floor_violation(
            Scenario::ZeroArgToolCallCleanStop,
            &events,
            crate::fakes::ZERO_ARG_TOOL_NAME,
            Some(FinishReason::ToolCalls),
            None,
            ZERO_ARG_CALLS,
        );
        assert!(
            !matches!(violation, Some(Violation::ToolCallsMismatch { .. })),
            "blank arguments must match a declared `{{}}`, got {violation:?}"
        );
    }

    /// A zero-argument scenario without declared calls compares nothing.
    #[test]
    fn a_zero_arg_scenario_without_declared_calls_fails() {
        let violation = crate::floor_violation(
            Scenario::ZeroArgToolCallCleanStop,
            &conforming(Scenario::ZeroArgToolCallCleanStop),
            crate::fakes::ZERO_ARG_TOOL_NAME,
            Some(FinishReason::ToolCalls),
            None,
            &[],
        );
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains("declares no calls"), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// A parallel scenario with one call did not serve parallel calls.
    #[test]
    fn a_single_call_in_the_parallel_scenario_fails() {
        let mut events = conforming(Scenario::ParallelToolCallCleanStop);
        events.retain(
            |e| !matches!(e, Ok(ModelEvent::ToolCallDelta { call_id, .. }) if call_id == "c2"),
        );
        let violation = crate::floor_violation(
            Scenario::ParallelToolCallCleanStop,
            &events,
            TOOL_NAME,
            Some(FinishReason::ToolCalls),
            None,
            PARALLEL_CALLS,
        );
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains("fewer than two"), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// Without declared calls the call comparison has nothing to compare, so
    /// it would pass with no evidence.
    #[test]
    fn a_parallel_scenario_without_declared_calls_fails() {
        let violation = crate::floor_violation(
            Scenario::ParallelToolCallCleanStop,
            &conforming(Scenario::ParallelToolCallCleanStop),
            TOOL_NAME,
            Some(FinishReason::ToolCalls),
            None,
            &[],
        );
        match violation {
            Some(Violation::InsufficientEvidence(text)) => {
                assert!(text.contains("declares no calls"), "{text}")
            }
            other => panic!("expected InsufficientEvidence, got {other:?}"),
        }
    }

    /// A call whose arguments do not parse is not the floor's business:
    /// assertion 10 names it exactly.
    #[test]
    fn unparseable_arguments_are_left_to_classify() {
        let mut events = conforming(Scenario::ParallelToolCallCleanStop);
        set_args(&mut events, "c2", "{\"city\":");
        let violation = crate::floor_violation(
            Scenario::ParallelToolCallCleanStop,
            &events,
            TOOL_NAME,
            Some(FinishReason::ToolCalls),
            None,
            PARALLEL_CALLS,
        );
        assert_eq!(violation, None);
        assert_eq!(
            classify(&events, Scenario::ParallelToolCallCleanStop, false),
            Some(Violation::ToolArgsNotJson {
                call_id: "c2".into()
            })
        );
    }

    /// A pair that only `UNCAPTURED` pins cannot be reported as declined. Both
    /// pinned checks must report it: `DECLINED` sees an unexpected decline,
    /// and `UNCAPTURED` sees a stale row.
    #[tokio::test]
    async fn a_declined_outcome_for_an_uncaptured_pair_fails() {
        let subject = Subject {
            declines: &[
                (
                    Scenario::FragmentedToolName,
                    "name arrives whole in toolUse start",
                ),
                (
                    Scenario::CancelAfterStopReason,
                    "no observable event between MessageStop and Metadata",
                ),
                (
                    Scenario::ErrorBeforeEndSentinel,
                    "the wire has no end sentinel after `metadata`",
                ),
                (Scenario::ReasoningCleanStop, "no captured reasoning stream"),
            ],
            uncaptured: &[],
            pinned_uncaptured: &[(Scenario::ReasoningCleanStop, "no captured reasoning stream")],
            ..Subject::conforming("bedrock")
        };
        let joined = tokio::spawn(async move { conforms_with_pinned(&subject).await }).await;
        let panic = joined
            .expect_err("a declined outcome for an uncaptured pair must panic")
            .into_panic();
        let message = panic
            .downcast_ref::<String>()
            .cloned()
            .expect("the panic carries a formatted message");
        assert!(
            message.contains("unexpected decline of ReasoningCleanStop"),
            "{message}"
        );
        assert!(
            message.contains("ReasoningCleanStop is pinned as uncaptured"),
            "{message}"
        );
    }

    /// A `bedrock` subject that serves `shape` for `CancelOnItem`.
    fn on_item_subject(shape: OnItemShape) -> Subject {
        Subject {
            cancel_on_item: shape,
            ..Subject::conforming("bedrock")
        }
    }

    /// One `Usage` and one `Finish`.
    fn usage_then_finish() -> Vec<Item> {
        vec![usage_event(), finish_event(FinishReason::Stop)]
    }

    /// One `Err`.
    fn one_err() -> Vec<Item> {
        vec![Err(ModelError::Unavailable)]
    }

    /// A trigger with a follower, and a stream that stops at the cancel.
    #[tokio::test]
    async fn cancel_on_item_conforming_passes() {
        assert_conforms(&on_item_subject(OnItemShape::conforming())).await;
    }

    /// The SMA-894 shape: the `Finish` of the trigger's batch after a cancel.
    #[tokio::test]
    #[should_panic(expected = "CancelOnItem — FinishOnCancel")]
    async fn cancel_on_item_finish_after_the_trigger_fails() {
        assert_conforms(&on_item_subject(OnItemShape::leaking(one_finish))).await;
    }

    /// A `Finish` behind another follower is still `FinishOnCancel`.
    #[tokio::test]
    #[should_panic(expected = "CancelOnItem — FinishOnCancel")]
    async fn cancel_on_item_finish_behind_a_usage_fails() {
        assert_conforms(&on_item_subject(OnItemShape::leaking(usage_then_finish))).await;
    }

    /// Any other item after the trigger is `EventAfterCancel`.
    #[tokio::test]
    #[should_panic(expected = "CancelOnItem — EventAfterCancel")]
    async fn cancel_on_item_other_item_after_the_trigger_fails() {
        assert_conforms(&on_item_subject(OnItemShape::leaking(one_delta))).await;
    }

    /// An `Err` after the trigger is `EventAfterCancel`, not a floor result.
    #[tokio::test]
    #[should_panic(expected = "CancelOnItem — EventAfterCancel")]
    async fn cancel_on_item_err_after_the_trigger_fails() {
        assert_conforms(&on_item_subject(OnItemShape::leaking(one_err))).await;
    }

    /// A trigger that is the last item before the gate withholds nothing on
    /// a cancel, so the scenario would pass with no test value.
    #[tokio::test]
    #[should_panic(expected = "no follower")]
    async fn cancel_on_item_trigger_with_no_follower_fails() {
        let shape = OnItemShape {
            followers: nothing,
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// The trigger is the first match. Here the first `Usage` has no
    /// follower. A second `Usage` with a follower comes after a silence,
    /// before the gate. A harness that chose the second one would pass.
    #[tokio::test]
    #[should_panic(expected = "no follower")]
    async fn cancel_on_item_matches_the_first_trigger_only() {
        let shape = OnItemShape {
            followers: nothing,
            late: usage_then_finish,
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// No item matches the trigger, and the stream ends. (A stream that
    /// waits at the gate instead gives a `Timeout`.)
    #[tokio::test]
    #[should_panic(expected = "never arrived")]
    async fn cancel_on_item_trigger_that_never_arrives_fails() {
        let shape = OnItemShape {
            ends_at_gate: true,
            ..OnItemShape::conforming()
        };
        let subject = Subject {
            trigger: Some(CancelTrigger::FirstNamedToolCall),
            ..on_item_subject(shape)
        };
        assert_conforms(&subject).await;
    }

    /// The wait for the trigger does not use the quiescence window, so a
    /// slow machine cannot fail the scenario.
    #[tokio::test]
    async fn cancel_on_item_slow_trigger_passes() {
        let shape = OnItemShape {
            trigger_delay: GATE_QUIESCENCE + Duration::from_millis(200),
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// Some loops end at an in-band terminal event while the gate holds.
    /// That is not a failure.
    #[tokio::test]
    async fn cancel_on_item_stream_that_ends_at_the_gate_passes() {
        let shape = OnItemShape {
            ends_at_gate: true,
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// A server that is not parked on the gate withheld nothing.
    #[tokio::test]
    #[should_panic(expected = "not parked")]
    async fn cancel_on_item_unparked_server_fails() {
        let shape = OnItemShape {
            gate: Gate::Finished,
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// A stream with no gate withholds nothing.
    #[tokio::test]
    #[should_panic(
        expected = "CancelOnItem — InsufficientEvidence(\"a cancellation scenario was served without a gate"
    )]
    async fn cancel_on_item_without_a_gate_fails() {
        let shape = OnItemShape {
            gate: Gate::Absent,
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// The control run proves nothing about a cancel run that serves
    /// another stream.
    #[tokio::test]
    #[should_panic(expected = "different streams")]
    async fn cancel_on_item_runs_that_differ_fail() {
        let shape = OnItemShape {
            second_call_differs: true,
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// A subject that serves the scenario must declare its trigger.
    #[tokio::test]
    #[should_panic(expected = "no trigger")]
    async fn cancel_on_item_without_a_trigger_fails() {
        let subject = Subject {
            trigger: None,
            ..on_item_subject(OnItemShape::conforming())
        };
        assert_conforms(&subject).await;
    }

    /// A trigger on a subject that does not serve the scenario is stale.
    #[tokio::test]
    #[should_panic(expected = "declares the trigger FirstUsage but did not serve CancelOnItem")]
    async fn cancel_on_item_trigger_without_the_scenario_fails() {
        let subject = Subject {
            trigger: Some(CancelTrigger::FirstUsage),
            ..Subject::conforming("openai/chat")
        };
        assert_conforms(&subject).await;
    }

    /// Run `assert_conforms_with` against the real tables and the test-only
    /// `KNOWN_GAPS` table `gaps`.
    async fn conforms_with_gaps(
        subject: &Subject,
        gaps: &[(&str, Scenario, KnownViolation, &str)],
    ) {
        assert_conforms_with(subject, DECLINED, UNCAPTURED, END_OF_BODY_TERMINATION, gaps).await;
    }

    /// A `bedrock` row for `CancelOnItem` that names `EventAfterCancel`.
    const BEDROCK_EVENT_AFTER_CANCEL: &[(&str, Scenario, KnownViolation, &str)] = &[(
        "bedrock",
        Scenario::CancelOnItem,
        KnownViolation::EventAfterCancel,
        "SMA-1",
    )];

    /// A row that names the violation of the pair excuses it.
    #[tokio::test]
    async fn known_gap_that_matches_passes() {
        let subject = on_item_subject(OnItemShape::leaking(one_delta));
        conforms_with_gaps(&subject, BEDROCK_EVENT_AFTER_CANCEL).await;
    }

    /// A row whose pair passes is stale.
    #[tokio::test]
    #[should_panic(expected = "stale")]
    async fn known_gap_whose_pair_passes_fails() {
        let subject = on_item_subject(OnItemShape::conforming());
        conforms_with_gaps(&subject, BEDROCK_EVENT_AFTER_CANCEL).await;
    }

    /// A row excuses only the violation that it names.
    #[tokio::test]
    #[should_panic(expected = "CancelOnItem — FinishOnCancel")]
    async fn known_gap_with_another_violation_fails() {
        let subject = on_item_subject(OnItemShape::leaking(one_finish));
        conforms_with_gaps(&subject, BEDROCK_EVENT_AFTER_CANCEL).await;
    }

    /// A row never excuses missing evidence.
    #[tokio::test]
    #[should_panic(expected = "no follower")]
    async fn known_gap_does_not_excuse_missing_evidence() {
        let shape = OnItemShape {
            followers: nothing,
            ..OnItemShape::conforming()
        };
        conforms_with_gaps(&on_item_subject(shape), BEDROCK_EVENT_AFTER_CANCEL).await;
    }

    /// The table applies to `CancelOnItem` only.
    #[tokio::test]
    #[should_panic(expected = "CancelOnItem only")]
    async fn known_gap_for_another_scenario_fails() {
        let subject = on_item_subject(OnItemShape::conforming());
        conforms_with_gaps(
            &subject,
            &[(
                "bedrock",
                Scenario::CleanStop,
                KnownViolation::EventAfterCancel,
                "SMA-1",
            )],
        )
        .await;
    }

    /// A cancelled stream must withhold `Finish`, so a declared
    /// `FinishReason` for `CancelOnItem` describes another fixture.
    #[tokio::test]
    #[should_panic(expected = "declares a FinishReason for CancelOnItem")]
    async fn cancel_on_item_with_a_finish_reason_fails() {
        let subject = Subject {
            finish_reason: FinishDecl::WrongOnCancelOnItem,
            ..on_item_subject(OnItemShape::conforming())
        };
        assert_conforms(&subject).await;
    }

    /// A row for a subject that declines `CancelOnItem` can never match, so it
    /// is stale.
    #[tokio::test]
    #[should_panic(
        expected = "has a row in KNOWN_GAPS (EventAfterCancel, SMA-1) but did not serve"
    )]
    async fn known_gap_for_an_unserved_pair_is_stale() {
        conforms_with_gaps(
            &Subject::conforming("openai/chat"),
            &[(
                "openai/chat",
                Scenario::CancelOnItem,
                KnownViolation::EventAfterCancel,
                "SMA-1",
            )],
        )
        .await;
    }

    /// The cancel run needs a parked server too: a cancel that withheld
    /// nothing proves nothing.
    #[tokio::test]
    #[should_panic(expected = "not parked on the gate in the cancel run")]
    async fn cancel_on_item_unparked_server_in_the_cancel_run_fails() {
        let shape = OnItemShape {
            cancel_gate: Some(Gate::Finished),
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// The cancel run needs a gate too.
    #[tokio::test]
    #[should_panic(expected = "the cancel run was served without a gate")]
    async fn cancel_on_item_without_a_gate_in_the_cancel_run_fails() {
        let shape = OnItemShape {
            cancel_gate: Some(Gate::Absent),
            ..OnItemShape::conforming()
        };
        assert_conforms(&on_item_subject(shape)).await;
    }

    /// The first-non-blank-token trigger skips blank text deltas.
    #[test]
    fn first_non_blank_token_skips_blank_deltas() {
        let t = CancelTrigger::FirstNonBlankToken;
        assert!(!t.matches(&ModelEvent::TokenDelta {
            text: String::new()
        }));
        assert!(!t.matches(&ModelEvent::TokenDelta { text: " \n".into() }));
        assert!(t.matches(&ModelEvent::TokenDelta { text: "{}".into() }));
        assert!(!t.matches(&ModelEvent::ToolCallDelta {
            call_id: "c".into(),
            name: Some("n".into()),
            args_delta: String::new(),
        }));
    }
}
