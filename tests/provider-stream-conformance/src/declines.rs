//! The pinned decline set (`DECLINED`), the pinned uncaptured set
//! (`UNCAPTURED`), the pinned end-of-body set (`END_OF_BODY_TERMINATION`) and
//! the pinned known-gap set (`KNOWN_GAPS`).

use crate::{Scenario, Violation};

/// Every (subject, scenario) pair that is expected to be declined, with its
/// reason. Mirrors the table in the design spec, §6.2.
///
/// The suite fails when the observed decline set differs from this in either
/// direction. Adding or removing a row is therefore a reviewed diff to a table,
/// never a one-line string literal in a match arm.
pub const DECLINED: &[(&str, Scenario, &str)] = &[
    // The tool name arrives whole in a single upstream event, so there is no
    // fragment to split.
    (
        "anthropic",
        Scenario::FragmentedToolName,
        "name arrives whole in content_block_start",
    ),
    (
        "gemini",
        Scenario::FragmentedToolName,
        "name arrives whole in functionCall",
    ),
    (
        "bedrock",
        Scenario::FragmentedToolName,
        "name arrives whole in toolUse start",
    ),
    (
        "openai/responses",
        Scenario::FragmentedToolName,
        "name arrives whole in output_item.added",
    ),
    // The window between "stop reason buffered" and "Finish emitted" lies
    // strictly between MessageStop and Metadata, with no event emitted in
    // between, so no gate edge exists.
    (
        "bedrock",
        Scenario::CancelAfterStopReason,
        "no observable event between MessageStop and Metadata",
    ),
    // terminal_events builds Usage and Finish from one upstream event, so
    // "stop reason observed but no Finish yet" is not a reachable state.
    (
        "openai/responses",
        Scenario::TruncatedAfterStopReason,
        "stop reason and Finish are the same event",
    ),
    (
        "openai/responses",
        Scenario::ErrorAfterStopReason,
        "stop reason and Finish are the same event",
    ),
    (
        "openai/responses",
        Scenario::CancelAfterStopReason,
        "stop reason and Finish are the same event",
    ),
    // The scenario serves an Anthropic thinking block, which no other
    // subject has.
    (
        "gemini",
        Scenario::ThinkingToolCallCleanStop,
        "the scenario serves an anthropic thinking block",
    ),
    (
        "bedrock",
        Scenario::ThinkingToolCallCleanStop,
        "the scenario serves an anthropic thinking block",
    ),
    (
        "litellm",
        Scenario::ThinkingToolCallCleanStop,
        "the scenario serves an anthropic thinking block",
    ),
    (
        "openai/chat",
        Scenario::ThinkingToolCallCleanStop,
        "the scenario serves an anthropic thinking block",
    ),
    (
        "openai/responses",
        Scenario::ThinkingToolCallCleanStop,
        "the scenario serves an anthropic thinking block",
    ),
    // The request never turns thinking on, so the wire carries no thought
    // parts.
    (
        "gemini",
        Scenario::ReasoningCleanStop,
        "the request never enables thought parts, so none arrive on the wire",
    ),
    // Chat Completions has no field for reasoning text.
    (
        "openai/chat",
        Scenario::ReasoningCleanStop,
        "the Chat Completions wire carries no reasoning text",
    ),
    // The OpenAI API sends one delta field per chunk: one text part or one
    // tool-call entry, and usage in its own chunk. Six tool-call turns on four
    // models and four text turns on two models showed this (SMA-958 design,
    // "The probes"). The chat loop can still batch for a chunk with content and
    // usage, or at `[DONE]` for a tool name with no arguments. Those shapes come
    // from OpenAI-compatible servers, not from the OpenAI API.
    (
        "openai/chat",
        Scenario::CancelOnItem,
        "the API sends one delta field per chunk and usage in its own chunk",
    ),
];

/// Every (subject, scenario) pair whose wire shape can occur for the provider
/// but has no fixture that meets the provenance rule yet. The fields are the
/// subject, the scenario, the reason and the follow-up Linear issue.
///
/// Like [`DECLINED`], the suite checks it in both directions. A row closes only
/// when a capture removes it or a reviewed edit moves it to [`DECLINED`].
pub const UNCAPTURED: &[(&str, Scenario, &str, &str)] = &[
    // A reasoning stream can occur for each of these subjects, but no
    // capture of one exists yet.
    (
        "bedrock",
        Scenario::ReasoningCleanStop,
        "no captured reasoning stream",
        "SMA-858",
    ),
    (
        "litellm",
        Scenario::ReasoningCleanStop,
        "no captured reasoning stream",
        "SMA-858",
    ),
    (
        "openai/responses",
        Scenario::ReasoningCleanStop,
        "no captured reasoning stream",
        "SMA-858",
    ),
    // Parallel tool calls can occur for each of these subjects, but no
    // capture of one exists yet. The repo fixtures for `anthropic` and
    // `openai/chat` are hand-authored; the others have only inline or typed
    // events.
    (
        "anthropic",
        Scenario::ParallelToolCallCleanStop,
        "no captured parallel tool-call stream",
        "SMA-859",
    ),
    (
        "bedrock",
        Scenario::ParallelToolCallCleanStop,
        "no captured parallel tool-call stream",
        "SMA-859",
    ),
    (
        "litellm",
        Scenario::ParallelToolCallCleanStop,
        "no captured parallel tool-call stream",
        "SMA-859",
    ),
    (
        "openai/chat",
        Scenario::ParallelToolCallCleanStop,
        "no captured parallel tool-call stream",
        "SMA-859",
    ),
    (
        "openai/responses",
        Scenario::ParallelToolCallCleanStop,
        "no captured parallel tool-call stream",
        "SMA-859",
    ),
    // The litellm loop can give two or more items from one upstream event. No
    // probed backend gave such a batch through LiteLLM 1.98.0: not Gemini and
    // not Anthropic (2026-12-17). So `CancelOnItem` has no trigger with a
    // follower to cancel on. SMA-961 tracks a backend that gives a batch.
    (
        "litellm",
        Scenario::CancelOnItem,
        "no probed backend gave two items from one chunk",
        "SMA-961",
    ),
];

/// Every subject whose wire has no in-band terminal event, with its reason.
/// For `ErrorAfterTerminalEvent`, such a subject declares no `FinishReason`,
/// and its stream must end with an `Err` and no `Finish`.
///
/// Like [`DECLINED`], the suite checks it in both directions. A subject cannot
/// move between in-band and end-of-body termination with a one-line change in
/// a match arm. The change needs a reviewed edit to this table.
pub const END_OF_BODY_TERMINATION: &[(&str, &str)] = &[(
    "gemini",
    "the wire has no in-band terminal event; the end of the body is the terminator",
)];

/// The contract violations that a [`KNOWN_GAPS`] row can name.
///
/// The set names contract violations only. So a row can never excuse missing
/// evidence (`InsufficientEvidence`), a `Timeout` or a wrong declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownViolation {
    /// [`Violation::EventAfterCancel`].
    EventAfterCancel,
    /// [`Violation::FinishOnCancel`].
    FinishOnCancel,
}

impl KnownViolation {
    /// Whether `violation` is the violation that this value names.
    pub fn matches(self, violation: &Violation) -> bool {
        matches!(
            (self, violation),
            (
                KnownViolation::EventAfterCancel,
                Violation::EventAfterCancel
            ) | (KnownViolation::FinishOnCancel, Violation::FinishOnCancel)
        )
    }
}

/// Every (subject, scenario) pair that is expected to FAIL, with the exact
/// violation and the Linear ticket that fixes it.
///
/// The suite checks it in both directions. A pair with a row must fail with
/// exactly the named violation. A pair with a row that passes, or that fails
/// with another violation, fails the suite. The table applies to
/// `CancelOnItem` only, so it cannot become a general way to silence a
/// failure. When the ticket lands, its PR removes the row.
pub const KNOWN_GAPS: &[(&str, Scenario, KnownViolation, &str)] = &[];

/// The scenarios that [`UNCAPTURED`] may name. Moving an older scenario into
/// the table needs a reviewed edit to this list.
#[cfg(test)]
const UNCAPTURED_SCENARIOS: &[Scenario] = &[
    Scenario::ReasoningCleanStop,
    Scenario::ParallelToolCallCleanStop,
    Scenario::CancelOnItem,
];

/// The subject names registered in `tests/conformance.rs` — one `mod` per
/// subject, each holding a `StreamUnderTest` impl whose `name()` returns one
/// of these strings.
///
/// [`DECLINED`] and [`UNCAPTURED`] are checked against this list because a typo'd subject name in
/// the table would otherwise be silently invisible: `pinned_problems`
/// only ever runs with a real subject's name, filtering [`DECLINED`] down to
/// the rows for that one subject. A row naming a subject that does not exist
/// never matches that filter for *any* real subject, so it is never checked
/// in either direction — not flagged as an unexpected decline, and not
/// flagged as a pinned decline that stopped happening. The reverse direction
/// (a real subject declining something absent from the table) does fail
/// loudly; this is the direction that previously did not.
#[cfg(test)]
const REGISTERED_SUBJECTS: &[&str] = &[
    "anthropic",
    "gemini",
    "bedrock",
    "litellm",
    "openai/chat",
    "openai/responses",
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Every subject named in [`DECLINED`] must be one this suite actually
    /// registers. Misspell one (e.g. `"bedrok"`) and this fails; the row
    /// would otherwise sit in the table forever, never compared against any
    /// real subject's observed declines.
    #[test]
    fn every_declined_subject_is_registered() {
        for (subject, scenario, reason) in DECLINED {
            assert!(
                REGISTERED_SUBJECTS.contains(subject),
                "DECLINED names {subject:?} for {scenario:?} ({reason:?}), which is not a \
                 registered subject name ({REGISTERED_SUBJECTS:?}) — check for a typo"
            );
        }
    }

    /// A typo'd subject in `END_OF_BODY_TERMINATION` would never be compared.
    #[test]
    fn every_end_of_body_subject_is_registered() {
        for (subject, reason) in END_OF_BODY_TERMINATION {
            assert!(
                REGISTERED_SUBJECTS.contains(subject),
                "END_OF_BODY_TERMINATION names {subject:?} ({reason:?}), which is not a \
                 registered subject name ({REGISTERED_SUBJECTS:?})"
            );
        }
    }

    /// No pair is both declined and uncaptured.
    #[test]
    fn no_pair_is_in_both_tables() {
        for (subject, scenario, _) in DECLINED {
            assert!(
                !UNCAPTURED
                    .iter()
                    .any(|(s, sc, _, _)| s == subject && sc == scenario),
                "{subject:?} / {scenario:?} is in both DECLINED and UNCAPTURED"
            );
        }
    }

    /// A typo'd subject in `UNCAPTURED` would never be compared.
    #[test]
    fn every_uncaptured_subject_is_registered() {
        for (subject, scenario, reason, _) in UNCAPTURED {
            assert!(
                REGISTERED_SUBJECTS.contains(subject),
                "UNCAPTURED names {subject:?} for {scenario:?} ({reason:?}), which is not a \
                 registered subject name ({REGISTERED_SUBJECTS:?})"
            );
        }
    }

    /// Each follow-up field is a Linear id, `SMA-` and digits.
    #[test]
    fn every_follow_up_is_a_linear_id() {
        for (subject, scenario, _, follow_up) in UNCAPTURED {
            let ok = follow_up
                .strip_prefix("SMA-")
                .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()));
            assert!(
                ok,
                "{subject:?} / {scenario:?}: follow-up {follow_up:?} is not SMA-<digits>"
            );
        }
    }

    /// No scenario may end up served by nobody.
    #[test]
    fn every_scenario_has_a_serving_subject() {
        for scenario in Scenario::ALL {
            let served = REGISTERED_SUBJECTS.iter().any(|name| {
                !DECLINED
                    .iter()
                    .any(|(s, sc, _)| s == name && sc == scenario)
                    && !UNCAPTURED
                        .iter()
                        .any(|(s, sc, _, _)| s == name && sc == scenario)
            });
            assert!(served, "{scenario:?} has no subject that serves it");
        }
    }

    /// `UNCAPTURED` names only scenarios from the explicit allow-list.
    #[test]
    fn uncaptured_rows_name_only_allow_listed_scenarios() {
        for (subject, scenario, _, _) in UNCAPTURED {
            assert!(
                UNCAPTURED_SCENARIOS.contains(scenario),
                "UNCAPTURED names {scenario:?} for {subject:?}, which is not in \
                 UNCAPTURED_SCENARIOS"
            );
        }
    }

    /// A typo'd subject in `KNOWN_GAPS` would never be compared.
    #[test]
    fn every_known_gap_subject_is_registered() {
        for (subject, scenario, violation, _) in KNOWN_GAPS {
            assert!(
                REGISTERED_SUBJECTS.contains(subject),
                "KNOWN_GAPS names {subject:?} for {scenario:?} ({violation:?}), which is not a \
                 registered subject name ({REGISTERED_SUBJECTS:?})"
            );
        }
    }

    /// Each ticket field is a Linear id, `SMA-` and digits.
    #[test]
    fn every_known_gap_ticket_is_a_linear_id() {
        for (subject, scenario, _, ticket) in KNOWN_GAPS {
            let ok = ticket
                .strip_prefix("SMA-")
                .is_some_and(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()));
            assert!(
                ok,
                "{subject:?} / {scenario:?}: ticket {ticket:?} is not SMA-<digits>"
            );
        }
    }

    /// The table applies to `CancelOnItem` only.
    #[test]
    fn known_gaps_name_only_cancel_on_item() {
        for (subject, scenario, _, _) in KNOWN_GAPS {
            assert_eq!(
                *scenario,
                Scenario::CancelOnItem,
                "KNOWN_GAPS names {scenario:?} for {subject:?}; the table applies to \
                 CancelOnItem only"
            );
        }
    }

    /// A known gap is a served pair, so it cannot also be declined or
    /// uncaptured.
    #[test]
    fn no_known_gap_is_declined_or_uncaptured() {
        for (subject, scenario, _, _) in KNOWN_GAPS {
            assert!(
                !DECLINED
                    .iter()
                    .any(|(s, sc, _)| s == subject && sc == scenario),
                "{subject:?} / {scenario:?} is in both KNOWN_GAPS and DECLINED"
            );
            assert!(
                !UNCAPTURED
                    .iter()
                    .any(|(s, sc, _, _)| s == subject && sc == scenario),
                "{subject:?} / {scenario:?} is in both KNOWN_GAPS and UNCAPTURED"
            );
        }
    }

    /// One (subject, scenario) pair has at most one row. A second row would
    /// be dead: the harness reads the first match only.
    #[test]
    fn no_known_gap_pair_has_two_rows() {
        for (at, (subject, scenario, _, _)) in KNOWN_GAPS.iter().enumerate() {
            assert!(
                !KNOWN_GAPS[at + 1..]
                    .iter()
                    .any(|(s, sc, _, _)| s == subject && sc == scenario),
                "KNOWN_GAPS has two rows for {subject:?} / {scenario:?}"
            );
        }
    }
}
