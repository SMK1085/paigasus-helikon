//! Finds the part of a finished message that did not go out as text deltas.
//!
//! After a cancel or a timeout, the workflow agents yield no deltas. They continue to
//! yield finished messages with the full content. [`BranchLedger`] keeps one state for
//! each branch path. The agents of one path run one after the other, so the text of a
//! model message starts with the join of its deltas, also after a cut.
//!
//! The rules do not read if the run was cut, so a consumer that maps the events late
//! gives the same output.
//!
//! # Limits
//!
//! - A custom agent that merges streams and sends no markers has one path. After a cut,
//!   the rest of a message can then be missing or come again.
//! - Such an agent can also put an `AgentUpdated` of one stream between a `ModelUsage`
//!   and the message of another. The text of that message can then come again, also in a
//!   normal run.
//! - A custom agent can change the text that it streamed. If the message starts with the
//!   first delta, the changed part does not go out. Else the full message comes after the
//!   deltas.
//! - After a model response with no message, a changed text can stay missing if the
//!   deltas hold all its characters in the same order. An example is the text `No.` after
//!   the delta `Not now.`.
//! - A custom agent can leave deltas that no message claims. A wrapper agent can then
//!   forward a `ModelUsage` and send a message with no deltas. That message can stay
//!   missing.
//! - A wrapper agent with no markers can forward a `ModelUsage` and a text that is equal
//!   to an older text. That text goes out again. The answer of a workflow agent with no
//!   markers does the same directly after a model response with no message.
//! - A graph with no markers and its sink agent can have the same name. The answer then
//!   comes two times.
//! - A wrapper agent of a workflow agent can send an own text that is equal to a finished
//!   text. It then counts as the answer of a workflow agent.
//! - Two custom agents of one path can send equal texts with no `ModelUsage`, one
//!   directly after the other. The second text does not go out.
//! - A delta that no message claims stays in memory until its branch ends.

use std::collections::{HashMap, HashSet};

use paigasus_helikon_core::AgentEvent;
use serde_json::{Map, Value};

/// The part of a finished message that did not go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finished {
    /// Nothing is missing.
    Complete,
    /// The text from byte `from` did not go out. If `from` is not 0, it continues the
    /// last text of this path.
    Rest {
        /// The first byte that did not go out.
        from: usize,
    },
    /// The answer of a workflow agent. It repeats what its branches said.
    Answer {
        /// True if the answer is equal to a finished text. Else it is a JSON object of
        /// finished texts.
        repeat: bool,
    },
    /// A JSON object of finished texts from an agent with no markers.
    Summary,
}

/// The last finished message of a path.
struct Message {
    /// The full text.
    text: String,
    /// The agent that the message names.
    agent: Option<String>,
    /// True when an `AgentUpdated` came after the message.
    agent_updated: bool,
}

/// The text of one branch path.
#[derive(Default)]
struct PathState {
    /// The join of the deltas that no message has claimed.
    open: String,
    /// The length of the first delta of `open`. It is 0 if a removal took a part of
    /// `open`, because the start of `open` is then not the start of a message.
    first_delta: usize,
    /// The bytes that [`Self::remove`] removed too many. They belong to messages that
    /// did not finish.
    debt: usize,
    /// True when `open` lost bytes that can belong to a message that did not finish.
    /// It is false again when `open` starts anew with no debt.
    removed: bool,
    /// The deltas that a changed custom message claimed. They can belong to a sibling
    /// that has no marker.
    draft: String,
    /// True when the last event was a `ModelUsage`. Core sends it directly before each
    /// message of a model. It shows if a message can be the answer of a workflow agent.
    after_usage: bool,
    /// The model responses that have no message yet. A custom agent that merges streams
    /// can put events of a sibling between a `ModelUsage` and its message. The count shows
    /// if a message can be from a model, although it is not directly after a usage. A
    /// response with only a call stays in the count.
    waiting: usize,
    /// The previous finished message.
    previous: Option<Message>,
}

impl PathState {
    /// Add a delta that is not empty.
    fn push(&mut self, text: &str) {
        if self.open.is_empty() {
            self.first_delta = text.len();
            self.removed = self.debt > 0;
        }
        self.open.push_str(text);
    }

    /// Compare a finished message with the deltas. `None` if they do not explain it.
    fn claim(&mut self, text: &str, agent: Option<&str>) -> Option<Finished> {
        // This comes before each comparison, because an equal delta can be from a
        // sibling with no marker.
        if !self.after_usage && self.repeats_previous(text, agent) {
            return Some(Finished::Complete);
        }
        // With no earlier removal, `open` holds all characters of a text that streamed. A
        // text that is not there is from a custom agent, also if a response still waits.
        let from_model = self.after_usage
            || (self.waiting > 0 && (self.removed || is_subsequence(text, &self.open)));
        if !self.open.is_empty() && text.starts_with(self.open.as_str()) {
            let from = self.open.len();
            let missing = text.len() - from;
            self.open.clear();
            if from_model && missing <= self.debt {
                // The text went out, but an earlier message took a part of it.
                self.debt -= missing;
                return Some(Finished::Complete);
            }
            return Some(if missing == 0 {
                Finished::Complete
            } else {
                Finished::Rest { from }
            });
        }
        if !from_model && !self.open.is_empty() {
            let trimmed = text.trim();
            if !trimmed.is_empty() && self.open.trim() == trimmed {
                self.open.clear();
                return Some(Finished::Complete);
            }
            // The agent changed the text that it streamed. The rest would come after the
            // old text, so it stays out.
            if self.first_delta > 0 && text.starts_with(&self.open[..self.first_delta]) {
                self.draft = std::mem::take(&mut self.open);
                return Some(Finished::Complete);
            }
        }
        if from_model && self.open.len() + self.debt >= text.len() {
            // If the characters are not there, the deltas belong to a sibling.
            if self.removed || is_subsequence(text, &self.open) {
                self.remove(text.len());
            }
            return Some(Finished::Complete);
        }
        if self.waiting > 0
            && !self.draft.is_empty()
            && text.strip_prefix(self.draft.as_str()) == Some(self.open.as_str())
        {
            self.draft.clear();
            self.open.clear();
            return Some(Finished::Complete);
        }
        None
    }

    /// Remove `len` bytes of `open`, less the debt. The deltas of siblings can be mixed,
    /// so only the number of bytes is exact. The caller checks that there are sufficient
    /// bytes.
    fn remove(&mut self, len: usize) {
        let from_debt = self.debt.min(len);
        self.debt -= from_debt;
        let wanted = len - from_debt;
        let mut end = wanted;
        while !self.open.is_char_boundary(end) {
            end += 1;
        }
        self.debt += end - wanted;
        self.open.drain(..end);
        if end > 0 {
            self.first_delta = 0;
            self.removed = true;
        }
    }

    /// True when a `GraphAgent` with one sink repeats the message of the sink, and an
    /// agent with no markers hides the path. The message names an agent that the previous
    /// message does not name, and no `AgentUpdated` came between them. A sequence sends
    /// `AgentUpdated`, so equal texts of its agents both go out.
    fn repeats_previous(&self, text: &str, agent: Option<&str>) -> bool {
        agent.is_some()
            && self.previous.as_ref().is_some_and(|previous| {
                !previous.agent_updated
                    && previous.text == text
                    && previous.agent.as_deref() != agent
            })
    }
}

/// Keeps, for each branch path, the text deltas that no finished message has claimed.
/// It does no I/O.
///
/// For each event that is not a marker, call [`Self::push`] or [`Self::finish`] if the
/// event has text, and then [`Self::note`].
pub(crate) struct BranchLedger {
    /// The state of each path that had an event. An event at a path removes the states
    /// below it. So a state below a path shows that an event came from below after the
    /// last event at that path.
    paths: HashMap<Vec<String>, PathState>,
    /// The texts of all finished messages of the run.
    finished: HashSet<String>,
    /// True after the first delta with text.
    streamed: bool,
}

impl BranchLedger {
    /// An empty ledger for one run.
    pub(crate) fn new() -> Self {
        Self {
            paths: HashMap::new(),
            finished: HashSet::new(),
            streamed: false,
        }
    }

    /// True after the first `push` with text.
    pub(crate) fn streamed(&self) -> bool {
        self.streamed
    }

    /// Record a `TokenDelta` that went out. An empty text has no effect.
    pub(crate) fn push(&mut self, path: &[String], text: &str) {
        if text.is_empty() {
            return;
        }
        self.streamed = true;
        self.paths.entry(path.to_vec()).or_default().push(text);
    }

    /// Compare a finished message with the deltas of its path. The caller skips messages
    /// with no text.
    pub(crate) fn finish(&mut self, path: &[String], text: &str, agent: Option<&str>) -> Finished {
        let from_below = self.paths.keys().any(|other| is_below(other, path));
        let state = self.paths.entry(path.to_vec()).or_default();
        let finished = if from_below && self.finished.contains(text) {
            Finished::Answer { repeat: true }
        } else if from_below && is_summary(&self.finished, text) {
            Finished::Answer { repeat: false }
        } else if let Some(finished) = state.claim(text, agent) {
            finished
        } else if !state.after_usage && is_summary(&self.finished, text) {
            Finished::Summary
        } else {
            Finished::Rest { from: 0 }
        };
        state.previous = Some(Message {
            text: text.to_owned(),
            agent: agent.map(str::to_owned),
            agent_updated: false,
        });
        self.finished.insert(text.to_owned());
        finished
    }

    /// Call this after each event that is not a marker, also after a `MessageOutput`.
    pub(crate) fn note(&mut self, path: &[String], event: &AgentEvent) {
        self.paths.retain(|other, _| !is_below(other, path));
        let state = self.paths.entry(path.to_vec()).or_default();
        state.after_usage = matches!(event, AgentEvent::ModelUsage { .. });
        match event {
            AgentEvent::ModelUsage { .. } => state.waiting += 1,
            AgentEvent::MessageOutput { .. } => state.waiting = state.waiting.saturating_sub(1),
            AgentEvent::AgentUpdated { .. } => {
                state.waiting = 0;
                // The next agent can stream the same text as the draft of this one.
                state.draft.clear();
                if let Some(previous) = &mut state.previous {
                    previous.agent_updated = true;
                }
            }
            _ => {}
        }
    }
}

/// `true` if `path` is below `ancestor`.
pub(crate) fn is_below(path: &[String], ancestor: &[String]) -> bool {
    path.len() > ancestor.len() && path.starts_with(ancestor)
}

/// True when `text` is a JSON object of finished texts. An agent with no text has an
/// empty value.
fn is_summary(finished: &HashSet<String>, text: &str) -> bool {
    serde_json::from_str::<Map<String, Value>>(text).is_ok_and(|object| {
        !object.is_empty()
            && object.values().all(|value| {
                value
                    .as_str()
                    .is_some_and(|value| value.is_empty() || finished.contains(value))
            })
    })
}

/// True when `all` holds the characters of `text` in the same order. Other characters
/// can be between them.
fn is_subsequence(text: &str, all: &str) -> bool {
    let mut all = all.chars();
    text.chars().all(|wanted| all.any(|have| have == wanted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use paigasus_helikon_core::{Item, TokenUsage};
    use std::collections::VecDeque;

    /// `a/b` is the path `["a", "b"]`. The empty string is the run itself.
    fn path(path: &str) -> Vec<String> {
        path.split('/')
            .filter(|key| !key.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// Calls the ledger in the order of the mappers.
    struct Run(BranchLedger);

    impl Run {
        fn new() -> Self {
            Self(BranchLedger::new())
        }

        /// A run that got `deltas` at the empty path.
        fn with(deltas: &[&str]) -> Self {
            let mut run = Self::new();
            for delta in deltas {
                run.d("", delta);
            }
            run
        }

        fn note(&mut self, at: &str, event: AgentEvent) {
            self.0.note(&path(at), &event);
        }

        /// A text delta.
        fn d(&mut self, at: &str, text: &str) {
            self.0.push(&path(at), text);
            self.note(
                at,
                AgentEvent::TokenDelta {
                    text: text.to_owned(),
                },
            );
        }

        /// A `ModelUsage`.
        fn u(&mut self, at: &str) {
            self.note(
                at,
                AgentEvent::ModelUsage {
                    usage: TokenUsage::default(),
                },
            );
        }

        /// A finished message.
        fn m<'a>(&mut self, at: &str, text: &str, agent: impl Into<Option<&'a str>>) -> Finished {
            let agent = agent.into();
            let finished = self.0.finish(&path(at), text, agent);
            self.note(
                at,
                AgentEvent::MessageOutput {
                    item: Item::AssistantMessage {
                        content: Vec::new(),
                        agent: agent.map(str::to_owned),
                    },
                },
            );
            finished
        }

        /// A `ModelUsage` and the message directly after it.
        fn um<'a>(&mut self, at: &str, text: &str, agent: impl Into<Option<&'a str>>) -> Finished {
            self.u(at);
            self.m(at, text, agent)
        }

        fn updated(&mut self, at: &str) {
            self.note(
                at,
                AgentEvent::AgentUpdated {
                    agent: "x".to_owned(),
                },
            );
        }

        fn call(&mut self, at: &str) {
            self.note(
                at,
                AgentEvent::ToolCallItem {
                    item: Item::ToolCall {
                        call_id: "1".to_owned(),
                        name: "lookup".to_owned(),
                        args: serde_json::json!({}),
                    },
                },
            );
        }

        fn turn(&mut self, at: &str) {
            self.note(at, AgentEvent::TurnStarted { turn: 2 });
        }

        /// The bytes that went out at the empty path and that no message claimed.
        fn unclaimed(&self) -> usize {
            self.0
                .paths
                .get(&path(""))
                .map_or(0, |state| state.open.len() + state.debt)
        }
    }

    fn rest(from: usize) -> Finished {
        Finished::Rest { from }
    }

    #[test]
    fn a_path_is_below_its_ancestors_only() {
        assert!(is_below(&path("a"), &path("")));
        assert!(is_below(&path("a/b"), &path("a")));
        assert!(is_below(&path("a/b/c"), &path("a")));
        assert!(!is_below(&path(""), &path("")));
        assert!(!is_below(&path("a"), &path("a")));
        assert!(!is_below(&path("a"), &path("a/b")));
        assert!(!is_below(&path("ab"), &path("a")));
        assert!(!is_below(&path("b/a"), &path("a")));
    }

    // One test for each rule.

    #[test]
    fn rule_1_a_workflow_answer_repeats_its_branches() {
        let mut run = Run::new();
        for (at, text) in [("a", "Hello"), ("b", "World")] {
            run.d(at, text);
            assert_eq!(run.um(at, text, at), Finished::Complete);
        }
        assert_eq!(
            run.m("", "{\"a\":\"Hello\",\"b\":\"World\"}", "par"),
            Finished::Answer { repeat: false }
        );

        let mut run = Run::new();
        assert_eq!(run.um("a", "Hello", "a"), rest(0));
        assert_eq!(
            run.m("", "Hello", "graph"),
            Finished::Answer { repeat: true }
        );
    }

    /// The last event at the path of the workflow agent ended the branches.
    #[test]
    fn rule_1_needs_an_event_from_below() {
        let mut run = Run::new();
        assert_eq!(run.um("a", "Hello", "a"), rest(0));
        assert_eq!(run.um("", "Hello", "b"), rest(0));
    }

    #[test]
    fn rule_2_an_agent_with_no_markers_repeats_the_previous_message() {
        let mut run = Run::with(&["hi"]);
        assert_eq!(run.um("", "hi", "sink"), Finished::Complete);
        assert_eq!(run.m("", "hi", "graph"), Finished::Complete);
        assert_eq!(run.um("", "hi", "other"), rest(0));
    }

    #[test]
    fn rule_3_gives_the_text_after_the_deltas() {
        let mut run = Run::with(&["Grö", "ße"]);
        assert_eq!(run.um("", "Größe 5", "a"), rest("Größe".len()));
        assert_eq!(run.um("", "Größe 5", "a"), rest(0));
    }

    #[test]
    fn rule_4_a_custom_agent_can_change_its_text() {
        let mut run = Run::with(&["Hello ", "world\n"]);
        assert_eq!(run.m("", "Hello world", "a"), Finished::Complete);
        run.d("", "Total ");
        run.d("", "41");
        assert_eq!(run.m("", "Total 42.", "a"), Finished::Complete);
        assert_eq!(run.unclaimed(), 0);
        assert_eq!(run.um("", "Hi", "a"), rest(0));
    }

    #[test]
    fn rule_5_a_mixed_stream_is_complete() {
        let mut run = Run::with(&["Hel", "Wor", "lo", "ld"]);
        assert_eq!(run.um("", "Hello", "a"), Finished::Complete);
        assert_eq!(run.um("", "World", "b"), Finished::Complete);
        assert_eq!(run.um("", "World", "b"), rest(0));
    }

    #[test]
    fn rule_6_an_object_of_finished_texts_is_a_summary() {
        let mut run = Run::new();
        assert_eq!(run.um("a", "ok", "a"), rest(0));
        assert_eq!(run.m("b", "{\"a\":\"ok\"}", "par"), Finished::Summary);
    }

    #[test]
    fn rule_7_a_text_with_no_deltas_comes_out() {
        let mut run = Run::new();
        assert_eq!(run.um("a", "ok", "a"), rest(0));
        assert_eq!(run.m("a", "done", "w"), rest(0));
    }

    // The sequences of the challenge record.

    #[test]
    fn an_equal_text_of_a_cut_sibling_comes_out() {
        let mut run = Run::new();
        run.um("a", "Yes", "a");
        assert_eq!(run.um("b", "Yes", "b"), rest(0));
    }

    #[test]
    fn a_model_json_object_comes_out() {
        let mut run = Run::new();
        run.um("a", "ok", "a");
        assert_eq!(run.um("b", "{\"status\":\"ok\"}", "b"), rest(0));
    }

    #[test]
    fn an_own_text_of_a_wrapper_comes_out() {
        let mut run = Run::new();
        run.d("a", "1");
        run.um("a", "1", "a");
        assert_eq!(run.m("", "Total: 42", "w"), rest(0));
    }

    #[test]
    fn a_changed_custom_message_comes_out() {
        let mut run = Run::with(&["A long draft answer"]);
        assert_eq!(run.m("", "Final.", "a"), rest(0));
    }

    #[test]
    fn a_trimmed_text_leaves_nothing() {
        for deltas in [["Hello ", "world\n"], ["\nHello", " world"]] {
            let mut run = Run::with(&deltas);
            assert_eq!(run.m("", "Hello world", "a"), Finished::Complete);
            run.updated("");
            assert_eq!(run.um("", "Safe answer", "b"), rest(0));
        }
    }

    #[test]
    fn a_longer_model_text_comes_out() {
        let mut run = Run::with(&["Hi"]);
        assert_eq!(run.um("", "A longer final answer", "a"), rest(0));
    }

    #[test]
    fn a_cut_message_gives_the_rest() {
        let mut run = Run::new();
        run.d("a", "Hel");
        run.d("b", "Wor");
        assert_eq!(run.um("a", "Hello", "a"), rest(3));
        assert_eq!(run.um("b", "World", "b"), rest(3));
    }

    #[test]
    fn a_sibling_event_does_not_hide_an_answer() {
        let mut run = Run::new();
        run.d("g/s", "x");
        run.um("g/s", "x", "s");
        run.d("o", "y");
        assert_eq!(run.m("g", "x", "g"), Finished::Answer { repeat: true });
    }

    #[test]
    fn surplus_bytes_are_subtracted() {
        let mut run = Run::with(&["€", "é", "a"]);
        for text in ["a", "€", "é"] {
            assert_eq!(run.um("", text, None), Finished::Complete, "{text}");
        }
        assert_eq!(run.unclaimed(), 0);
    }

    #[test]
    fn a_new_invocation_starts_empty() {
        let mut run = Run::new();
        run.d("a", "left");
        run.updated("");
        assert_eq!(run.um("a", "leftover", "a"), rest(0));
    }

    // Cases that the rules of the byte count alone do not cover.

    /// The message `€` takes the first `b` and leaves a surplus of one byte. The text
    /// `bb` starts with the `b` that is left, but all of it went out.
    #[test]
    fn a_surplus_byte_is_no_missing_text() {
        let mut run = Run::with(&["b", "€", "b"]);
        assert_eq!(run.um("", "€", "a"), Finished::Complete);
        assert_eq!(run.um("", "bb", "b"), Finished::Complete);
        assert_eq!(run.unclaimed(), 0);
    }

    /// The remembered draft must not hide a message of the next agent.
    #[test]
    fn a_changed_draft_is_forgotten_after_an_agent_update() {
        let mut run = Run::with(&["See", " the log"]);
        assert_eq!(run.m("", "See x", "w"), Finished::Complete);
        run.updated("");
        assert_eq!(run.um("", "See the log", "a"), rest(0));
    }

    /// After a removal, the start of the unclaimed text is no longer a full delta.
    #[test]
    fn a_partly_removed_delta_is_no_start_of_a_message() {
        let mut run = Run::with(&["xxa", "b"]);
        assert_eq!(run.um("", "xb", "a"), Finished::Complete);
        assert_eq!(run.m("", "any text", "w"), rest(0));
    }

    // Runs of one path. The answers are those of the ledger with no paths.

    #[test]
    fn a_model_message_is_complete_with_no_cut() {
        let mut run = Run::with(&["See", " the", "In", " the", " log", " end"]);
        assert_eq!(run.um("", "See the log", None), Finished::Complete);
        assert_eq!(run.um("", "In the end", None), Finished::Complete);
    }

    #[test]
    fn a_model_message_does_not_repeat_the_previous_one() {
        let mut run = Run::new();
        assert_eq!(run.m("", "hi", "a"), rest(0));
        assert_eq!(run.um("", "hi", "b"), rest(0));
    }

    #[test]
    fn an_agent_update_counts_for_one_message_only() {
        let mut run = Run::new();
        run.updated("");
        assert_eq!(run.m("", "hi", "a"), rest(0));
        assert_eq!(run.m("", "hi", "b"), Finished::Complete);
    }

    #[test]
    fn a_runner_with_no_deltas_gives_the_full_text() {
        let mut run = Run::new();
        run.u("");
        assert!(!run.0.streamed());
        assert_eq!(run.m("", "hi", None), rest(0));
    }

    #[test]
    fn an_empty_delta_is_ignored() {
        let mut run = Run::new();
        run.d("a", "");
        assert!(!run.0.streamed());
        run.d("a", "hi");
        assert!(run.0.streamed());
    }

    #[test]
    fn usage_must_come_directly_before() {
        let mut run = Run::with(&["x"]);
        run.u("");
        run.turn("");
        assert_eq!(run.m("", "hi", None), rest(0));
    }

    #[test]
    fn equal_texts_of_a_sequence_both_come_out() {
        let mut run = Run::new();
        assert_eq!(run.m("", "hi", "a"), rest(0));
        run.updated("");
        assert_eq!(run.m("", "hi", "b"), rest(0));
    }

    #[test]
    fn equal_texts_of_one_agent_both_come_out() {
        let mut run = Run::new();
        assert_eq!(run.m("", "hi", "a"), rest(0));
        assert_eq!(run.m("", "hi", "a"), rest(0));
    }

    #[test]
    fn a_named_message_repeats_an_unnamed_one() {
        let mut run = Run::new();
        assert_eq!(run.m("", "hi", None), rest(0));
        assert_eq!(run.m("", "hi", "b"), Finished::Complete);
    }

    #[test]
    fn an_unnamed_message_repeats_nothing() {
        for previous in [Some("a"), None] {
            let mut run = Run::new();
            assert_eq!(run.m("", "hi", previous), rest(0));
            assert_eq!(run.m("", "hi", None), rest(0), "{previous:?}");
        }
    }

    #[test]
    fn a_json_object_of_finished_texts_is_a_summary() {
        let after_two = |text: &str| {
            let mut run = Run::new();
            run.m("", "Hello", "a");
            run.m("", "World", "b");
            run.m("", text, "par")
        };
        assert_eq!(
            after_two("{\"a\":\"Hello\",\"b\":\"World\",\"c\":\"\"}"),
            Finished::Summary
        );
        assert_eq!(after_two("{\"a\":\"Hello\",\"b\":\"Other\"}"), rest(0));
        assert_eq!(after_two("{\"a\":\"Hello\",\"b\":1}"), rest(0));
        assert_eq!(after_two("{}"), rest(0));
    }

    #[test]
    fn a_summary_can_come_after_an_agent_update() {
        let mut run = Run::new();
        run.m("", "Hello", "a");
        run.updated("");
        assert_eq!(run.m("", "{\"a\":\"Hello\"}", "par"), Finished::Summary);
    }

    #[test]
    fn a_summary_can_come_after_an_unnamed_message() {
        let mut run = Run::new();
        run.m("", "Hello", None);
        assert_eq!(run.m("", "{\"a\":\"Hello\"}", "par"), Finished::Summary);
    }

    /// A wrapper agent can forward the usage and the message of an inner model with no
    /// deltas.
    #[test]
    fn a_wrapper_message_with_no_deltas_comes_out() {
        let mut run = Run::with(&["Draft."]);
        assert_eq!(run.um("", "Draft.", "a"), Finished::Complete);
        run.updated("");
        assert_eq!(run.um("", "Safe answer.", "b"), rest(0));
    }

    #[test]
    fn an_added_footer_comes_out() {
        let mut run = Run::with(&["Hello"]);
        assert_eq!(run.m("", "Hello. Source: x", "a"), rest(5));
    }

    #[test]
    fn a_blank_message_does_not_count_as_trimmed() {
        assert_eq!(Run::new().m("", "\n", "a"), rest(0));
        assert_eq!(Run::with(&[" "]).m("", "\n", "a"), rest(0));
    }

    /// A changed end does not go out after the old end.
    #[test]
    fn a_corrected_end_stays_out() {
        let mut run = Run::with(&["Total ", "41"]);
        assert_eq!(run.m("", "Total 42.", "a"), Finished::Complete);
    }

    #[test]
    fn a_streamed_object_with_an_empty_text_is_no_summary() {
        let mut run = Run::with(&["{\"error\":", "\"\"}"]);
        assert_eq!(run.m("", "{\"error\":\"\"}", "a"), Finished::Complete);
    }

    /// The delta of a sibling at the end hides the text from the trim rule.
    #[test]
    fn a_streamed_object_with_a_finished_text_is_no_summary() {
        for sibling in [&[][..], &["x"][..]] {
            let mut run = Run::with(&["ok"]);
            assert_eq!(run.um("", "ok", "a"), Finished::Complete);
            run.updated("");
            for delta in ["{\"status\":", "\"ok\"}"].iter().chain(sibling) {
                run.d("", delta);
            }
            assert_eq!(
                run.m("", "{\"status\":\"ok\"}", "b"),
                Finished::Complete,
                "{sibling:?}"
            );
        }
    }

    /// The short message of a wrapper agent must not take the deltas of its
    /// sibling. The end of the short message stays missing.
    #[test]
    fn a_wrapper_message_leaves_the_deltas_of_a_sibling() {
        let mut run = Run::with(&["See", " the log"]);
        assert_eq!(run.um("", "See x", "w"), Finished::Complete);
        assert_eq!(run.unclaimed(), "See the log".len());
        assert_eq!(run.um("", "See the log", "a"), Finished::Complete);
    }

    #[test]
    fn a_silent_custom_message_leaves_the_deltas_of_a_sibling() {
        let mut run = Run::with(&["See", " the log"]);
        assert_eq!(run.m("", "See x", "w"), Finished::Complete);
        assert_eq!(run.um("", "See the log", "a"), Finished::Complete);
        // The draft counts one time.
        assert_eq!(run.um("", "See the log", "a"), rest(0));
    }

    /// The draft also counts if an event of a sibling comes between the usage and the
    /// message.
    #[test]
    fn a_draft_counts_for_a_waiting_response() {
        let mut run = Run::with(&["See", " the log"]);
        assert_eq!(run.m("", "See x", "w"), Finished::Complete);
        run.u("");
        run.call("");
        assert_eq!(run.m("", "See the log", "a"), Finished::Complete);
    }

    /// A parallel agent with no markers has a graph with one sink and a model branch
    /// with an equal text. The repeat of the graph must not take the deltas of the model
    /// branch.
    #[test]
    fn a_graph_repeat_leaves_the_deltas_of_a_sibling() {
        let mut run = Run::with(&["hi", "hi"]);
        assert_eq!(run.um("", "hi", "sink"), Finished::Complete);
        assert_eq!(run.m("", "hi", "graph"), Finished::Complete);
        assert_eq!(run.um("", "hi", "b"), Finished::Complete);
    }

    /// A run that got a finished model message `hi`, then an empty model response. The
    /// response gives a `ModelUsage` and no message.
    fn after_an_empty_response() -> Run {
        let mut run = Run::with(&["hi"]);
        assert_eq!(run.um("", "hi", "a"), Finished::Complete);
        run.turn("");
        run.u("");
        run
    }

    #[test]
    fn a_new_text_after_an_empty_response_comes_out() {
        for text in ["bye", "{\"a\":\"bye\"}"] {
            assert_eq!(after_an_empty_response().m("", text, "w"), rest(0));
        }
    }

    /// The documented limit: with no markers, an answer after an empty response
    /// looks like a model message. The first ledger did not send it again.
    #[test]
    fn an_answer_with_no_markers_after_an_empty_response_comes_again() {
        for text in ["hi", "{\"a\":\"hi\"}"] {
            assert_eq!(after_an_empty_response().m("", text, "graph"), rest(0));
        }
    }

    /// The documented limit: a wrapper agent forwards a usage and an older equal text.
    #[test]
    fn an_older_text_after_a_usage_comes_again() {
        let mut run = after_an_empty_response();
        run.d("", "saved");
        assert_eq!(run.m("", "saved", "b"), Finished::Complete);
        run.updated("");
        assert_eq!(run.um("", "hi", "graph"), rest(0));
    }

    /// The markers show that the message is an answer, also after an empty response.
    #[test]
    fn an_answer_with_markers_after_an_empty_response_is_an_answer() {
        let mut run = Run::new();
        run.d("a", "hi");
        assert_eq!(run.um("a", "hi", "a"), Finished::Complete);
        run.turn("a");
        run.u("a");
        assert_eq!(run.m("", "hi", "graph"), Finished::Answer { repeat: true });
    }

    /// With no deltas in the run, two equal model messages both come out.
    #[test]
    fn equal_model_texts_of_a_runner_with_no_deltas_both_come_out() {
        let mut run = Run::new();
        for agent in ["a", "b"] {
            assert_eq!(run.um("", "hi", agent), rest(0));
        }
    }

    #[test]
    fn a_model_message_is_complete_with_no_match() {
        let mut run = Run::with(&["a ,", "a", " in , a", " ", ",", " in"]);
        assert_eq!(run.um("", "a ,", None), Finished::Complete);
        assert_eq!(run.um("", "a in , a , in", None), Finished::Complete);
    }

    /// The documented limit: old deltas that no message claimed hide that the message of
    /// a wrapper agent has no deltas.
    #[test]
    fn old_deltas_hide_a_wrapper_message() {
        let mut run = Run::with(&["Checking the balance..."]);
        run.updated("");
        assert_eq!(run.um("", "Safe answer.", "b"), Finished::Complete);

        let mut run = Run::with(&["A long draft answer"]);
        assert_eq!(run.m("", "Final.", "a"), rest(0));
        run.updated("");
        assert_eq!(run.um("", "Safe answer.", "b"), Finished::Complete);
    }

    /// The documented limit: the names do not show that the graph repeats its sink.
    #[test]
    fn a_graph_with_no_markers_and_the_name_of_its_sink_repeats() {
        let mut run = Run::with(&["hi"]);
        assert_eq!(run.um("", "hi", "bot"), Finished::Complete);
        assert_eq!(run.m("", "hi", "bot"), rest(0));
    }

    /// A merge with no markers can put a delta of a sibling between a usage and its
    /// message.
    #[test]
    fn a_merge_that_splits_a_usage_from_its_message_is_complete() {
        let mut run = Run::with(&["Hel", "Wor", "lo"]);
        run.u("");
        run.d("", "ld");
        assert_eq!(run.m("", "Hello", "a"), Finished::Complete);
        assert_eq!(run.um("", "World", "b"), Finished::Complete);
        assert_eq!(run.unclaimed(), 0);
    }

    /// `SelectAll` alternates two ready streams, so two usages can come before the first
    /// message.
    #[test]
    fn a_merge_with_alternating_streams_is_complete() {
        let mut run = Run::with(&["Hel", "Wor", "lo", "ld"]);
        run.u("");
        run.u("");
        assert_eq!(run.m("", "Hello", "a"), Finished::Complete);
        assert_eq!(run.m("", "World", "b"), Finished::Complete);
        assert_eq!(run.unclaimed(), 0);
    }

    /// The call of a sibling can come between a usage and its message.
    #[test]
    fn a_merge_with_a_call_before_a_message_is_complete() {
        let mut run = Run::with(&["an", "a"]);
        run.u("");
        run.u("");
        assert_eq!(run.m("", "a", "b"), Finished::Complete);
        run.call("");
        assert_eq!(run.m("", "an", "a"), Finished::Complete);
        assert_eq!(run.unclaimed(), 0);
    }

    /// A response can hold only a call. It must not hide the answer of a workflow agent
    /// with no markers.
    #[test]
    fn an_answer_with_no_markers_after_a_tool_round_comes_once() {
        for (answer, expected) in [
            ("hi", Finished::Complete),
            ("{\"a\":\"hi\"}", Finished::Summary),
        ] {
            let mut run = Run::new();
            run.u("");
            run.call("");
            run.d("", "hi");
            assert_eq!(run.um("", "hi", "a"), Finished::Complete);
            assert_eq!(run.m("", answer, "flow"), expected);
        }
    }

    /// A response with only a call has no message. The rules for a changed text must also
    /// apply after it.
    #[test]
    fn a_changed_text_after_a_tool_round_is_no_model_text() {
        for (deltas, text, expected) in [
            (&["A long draft answer"][..], "Final.", rest(0)),
            (&["Total ", "41"][..], "Total 42.", Finished::Complete),
        ] {
            let mut run = Run::new();
            run.u("");
            run.call("");
            for delta in deltas {
                run.d("", delta);
            }
            assert_eq!(run.m("", text, "a"), expected, "{text}");
        }
    }

    /// A linear congruential generator. A fixed seed makes each run the same.
    struct Lcg(u64);

    impl Lcg {
        /// A number in `0..bound`.
        fn below(&mut self, bound: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            // The high bits have the longer period.
            (self.0 >> 33) as usize % bound
        }
    }

    /// Split `text` into deltas at random character boundaries.
    fn random_chunks<'a>(rng: &mut Lcg, text: &'a str) -> VecDeque<&'a str> {
        let mut chunks = VecDeque::new();
        let mut start = 0;
        for (end, _) in text.char_indices().skip(1) {
            if rng.below(3) == 0 {
                chunks.push_back(&text[start..end]);
                start = end;
            }
        }
        chunks.push_back(&text[start..]);
        chunks
    }

    /// A text of 1 to `max` words.
    fn random_text(rng: &mut Lcg, words: &[&str], max: usize) -> String {
        (0..1 + rng.below(max))
            .map(|_| words[rng.below(words.len())])
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Agents with no markers stream at the same time. With no cut, no text is missing
    /// and none comes again. The multi-byte words leave a surplus at a removal. An empty
    /// model response can come before each message.
    #[test]
    fn random_mixed_streams_with_no_cut_are_complete() {
        const WORDS: [&str; 8] = ["the", "a", "an", ",", "log", "in", "€", "é"];
        let mut rng = Lcg(1131);
        for _ in 0..20_000 {
            let texts: Vec<String> = (0..2 + rng.below(3))
                .map(|_| random_text(&mut rng, &WORDS, 12))
                .collect();
            let mut streams: Vec<_> = texts
                .iter()
                .map(|text| random_chunks(&mut rng, text))
                .collect();
            let mut run = Run::new();
            let mut live: Vec<usize> = (0..streams.len()).collect();
            while !live.is_empty() {
                let pick = rng.below(live.len());
                let i = live[pick];
                if let Some(chunk) = streams[i].pop_front() {
                    run.d("", chunk);
                    continue;
                }
                live.swap_remove(pick);
                if rng.below(2) == 0 {
                    run.u("");
                    run.turn("");
                }
                let finished = run.um("", &texts[i], None);
                assert_eq!(finished, Finished::Complete, "texts: {texts:?}");
            }
            assert_eq!(run.unclaimed(), 0, "texts: {texts:?}");
        }
    }

    /// The next event of a branch.
    enum Step {
        Delta(String),
        Usage,
        Message,
        ToolCall,
    }

    /// The events of `messages` responses of a plain model agent.
    fn random_agent(rng: &mut Lcg, messages: usize) -> (Vec<String>, VecDeque<Step>) {
        const WORDS: [&str; 6] = ["the", "a", "an", "log", "€", "é"];
        let mut texts = Vec::new();
        let mut steps = VecDeque::new();
        for _ in 0..messages {
            let text = random_text(rng, &WORDS, 5);
            steps.extend(
                random_chunks(rng, &text)
                    .into_iter()
                    .map(|chunk| Step::Delta(chunk.to_owned())),
            );
            steps.extend([Step::Usage, Step::Message]);
            if rng.below(3) == 0 {
                steps.push_back(Step::ToolCall);
            }
            // A response with only one or two calls.
            if rng.below(4) == 0 {
                steps.extend([Step::Usage, Step::ToolCall]);
                if rng.below(2) == 0 {
                    steps.push_back(Step::ToolCall);
                }
            }
            texts.push(text);
        }
        (texts, steps)
    }

    /// Merge 2 or 3 plain model agents with no markers. Gives the first message that is
    /// not complete, with all events before it.
    fn random_merge(rng: &mut Lcg) -> Result<(), String> {
        let mut agents: Vec<_> = (0..2 + rng.below(2))
            .map(|_| {
                let messages = 1 + rng.below(3);
                random_agent(rng, messages)
            })
            .collect();
        let mut run = Run::new();
        let mut log = Vec::new();
        loop {
            let live: Vec<usize> = (0..agents.len())
                .filter(|&i| !agents[i].1.is_empty())
                .collect();
            if live.is_empty() {
                return Ok(());
            }
            let i = live[rng.below(live.len())];
            let (texts, steps) = &mut agents[i];
            match steps.pop_front() {
                Some(Step::Delta(chunk)) => {
                    log.push(format!("d({chunk})"));
                    run.d("", &chunk);
                }
                Some(Step::Usage) => {
                    log.push(format!("u{i}"));
                    run.u("");
                }
                Some(Step::Message) => {
                    let text = texts.remove(0);
                    log.push(format!("m{i}({text})"));
                    let finished = run.m("", &text, ["a", "b", "c"][i]);
                    if finished != Finished::Complete {
                        return Err(format!("{} gives {finished:?}", log.join(" ")));
                    }
                }
                Some(Step::ToolCall) => {
                    log.push(format!("call{i}"));
                    run.call("");
                }
                None => unreachable!("the agent is live"),
            }
        }
    }

    #[test]
    fn random_merges_of_model_agents_are_complete() {
        let mut rng = Lcg(1135);
        for _ in 0..20_000 {
            random_merge(&mut rng).unwrap();
        }
    }

    /// A branch of the randomized test.
    struct Branch {
        at: &'static str,
        /// The messages that the branch did not start.
        left: usize,
        /// The rest of the events of the present message.
        steps: VecDeque<Step>,
        /// The present message.
        text: String,
        /// The join of the finished messages.
        expected: String,
        /// The text that a client got.
        got: String,
    }

    /// Model agents run in branches, and a cut removes all later deltas. A client must
    /// get exactly the finished texts of each branch.
    #[test]
    fn random_branches_with_a_cut_give_the_exact_text() {
        const PATHS: [&str; 4] = ["g/a", "g/b", "c", "d"];
        const WORDS: [&str; 5] = ["the", "a", "ä", "€", "ok"];
        let mut rng = Lcg(1135);
        for round in 0..20_000 {
            let mut run = Run::new();
            let mut finished: Vec<String> = Vec::new();
            let mut events_to_cut = rng.below(60);
            let mut branches: Vec<Branch> = PATHS[..2 + rng.below(3)]
                .iter()
                .map(|at| Branch {
                    at,
                    left: 1 + rng.below(3),
                    steps: VecDeque::new(),
                    text: String::new(),
                    expected: String::new(),
                    got: String::new(),
                })
                .collect();
            loop {
                let live: Vec<usize> = (0..branches.len())
                    .filter(|&i| branches[i].left > 0 || !branches[i].steps.is_empty())
                    .collect();
                if live.is_empty() {
                    break;
                }
                let branch = &mut branches[live[rng.below(live.len())]];
                if branch.steps.is_empty() {
                    branch.left -= 1;
                    branch.text = if !finished.is_empty() && rng.below(3) == 0 {
                        let value = &finished[rng.below(finished.len())];
                        serde_json::json!({ "k": value }).to_string()
                    } else {
                        random_text(&mut rng, &WORDS, 3)
                    };
                    branch.steps = random_chunks(&mut rng, &branch.text)
                        .into_iter()
                        .map(|chunk| Step::Delta(chunk.to_owned()))
                        .chain([Step::Usage, Step::Message])
                        .collect();
                }
                match branch.steps.pop_front() {
                    Some(Step::Delta(_)) if events_to_cut == 0 => {}
                    Some(Step::Delta(chunk)) => {
                        run.d(branch.at, &chunk);
                        branch.got.push_str(&chunk);
                    }
                    Some(Step::Usage) => run.u(branch.at),
                    Some(Step::ToolCall) => unreachable!("the branches call no tool"),
                    Some(Step::Message) => {
                        match run.m(branch.at, &branch.text, "model") {
                            Finished::Complete => {}
                            Finished::Rest { from } => branch.got.push_str(&branch.text[from..]),
                            other => panic!("round {round}: {other:?} for {:?}", branch.text),
                        }
                        branch.expected.push_str(&branch.text);
                        assert_eq!(branch.got, branch.expected, "round {round}");
                        finished.push(branch.text.clone());
                    }
                    None => unreachable!("a message has steps"),
                }
                events_to_cut = events_to_cut.saturating_sub(1);
            }
            // The answer of the parallel agent, then an object from an agent with no
            // markers.
            let answer = |key: &str| serde_json::json!({ key: finished[0] }).to_string();
            assert_eq!(
                run.m("", &answer("par"), "par"),
                Finished::Answer { repeat: false }
            );
            run.updated("");
            assert_eq!(run.m("", &answer("w"), "w"), Finished::Summary);
        }
    }
}
