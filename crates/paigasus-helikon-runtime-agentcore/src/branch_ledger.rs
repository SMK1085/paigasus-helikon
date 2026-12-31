//! Finds the part of a finished message that did not go out as text deltas.
//!
//! After a cancel or a timeout, the workflow agents yield no deltas. They continue to
//! yield finished messages with the full content. [`BranchLedger`] keeps one state for
//! each branch path. The agents of one path run one after the other, so the text of a
//! model message starts with the join of its deltas, also after a cut.
//!
//! The answer of a workflow agent repeats texts of its branches. So a finished text counts
//! as repeated only if its message was at the path of the answer or below it. An equal
//! text of a sibling does not count.
//!
//! The rules do not read if the run was cut, so a consumer that maps the events late
//! gives the same output.
//!
//! A text that the deltas do not explain goes out in full. So a text can come again, but
//! it does not stay missing. The limits name the exceptions.
//!
//! # Limits
//!
//! All of them are for custom agents.
//!
//! - An agent that merges streams and sends no markers has one path. Two of its streams
//!   can have equal deltas. The match can then take the wrong one, and a text comes again.
//!   The match also keeps only [`MAX_OFFSETS`] offsets of a long text.
//! - A message of such a merge can come again in full, because a delta of a sibling can
//!   count as the start of a message. Example: the deltas `The` and ` cat` are from agent
//!   `a`, and the message `The end` of agent `w` comes between them. It claims `The`, so
//!   the message `The cat` of `a` comes again in full. This occurs also in a run with no
//!   cut, but after a cut it is more frequent.
//! - An agent can change the text that it streamed. White space at the ends does not
//!   count as a change. If the agent sends no `ModelUsage`, and the message starts with
//!   the first delta, the changed part does not go out. Else the full message comes after
//!   the deltas. The first delta can also be from a sibling, so the end of a message with
//!   no deltas can stay missing.
//! - Deltas that no message claimed stay. A later message with exactly their text does not
//!   go out again.
//! - A wrapper agent can forward a `ModelUsage` and a text that is equal to an older text.
//!   That text goes out again. The answer of a workflow agent with no markers does the
//!   same directly after a model response with no message.
//! - A graph with no markers and its sink agent can have the same name. The answer then
//!   comes two times.
//! - A wrapper agent of a workflow agent can send an own text that is equal to a finished
//!   text of its path or below it. It then counts as the answer of a workflow agent.
//! - An agent with no `ModelUsage` can send an own message that is a JSON object of
//!   finished texts of its path or below it. It then counts as a summary, and A2A does not
//!   send it in a run that streamed text.
//! - Two agents of one path can send equal texts with no `ModelUsage`, one directly after
//!   the other. The second text does not go out.
//! - A delta that no message claims stays in memory until its branch ends.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};

use paigasus_helikon_core::AgentEvent;
use serde_json::{Map, Value};

/// The number of offsets, after offset 0, that the exact match keeps. The limit makes the
/// cost linear in the number of deltas.
const MAX_OFFSETS: usize = 64;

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
        /// True if the answer repeats one message, usually the last one of a branch.
        /// Else it is a JSON object of finished texts. Two equal objects of a loop are
        /// two answers, not a repeat.
        repeat: bool,
    },
    /// A JSON object of finished texts from an agent with no markers. At least one value is
    /// not empty.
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

/// One step of a path through the deltas. A node never changes, so a later delta cannot
/// change a path that exists.
struct Node {
    /// The index of the delta of this step.
    delta: usize,
    /// The node before this step.
    prev: Option<usize>,
}

/// The text of one branch path.
#[derive(Default)]
struct PathState {
    /// The deltas that no message has claimed, in arrival order.
    deltas: Vec<String>,
    /// The index in `deltas` where the present message starts.
    mark: usize,
    /// True when the last event was a `ModelUsage`. Core sends it directly before each
    /// message of a model.
    after_usage: bool,
    /// The previous finished message.
    previous: Option<Message>,
}

impl PathState {
    /// Compare a finished message with the deltas. `None` if they do not explain it.
    fn claim(&mut self, text: &str, agent: Option<&str>) -> Option<Finished> {
        // This comes before each comparison, because an equal delta can be from a
        // sibling with no marker.
        if !self.after_usage && self.repeats_previous(text, agent) {
            return Some(Finished::Complete);
        }
        let present = self.deltas[self.mark..].concat();
        if !present.is_empty() && present == text {
            self.deltas.truncate(self.mark);
            return Some(Finished::Complete);
        }
        // This comes before the prefix, because the present deltas can be those of a
        // sibling that starts with the same words.
        if let Some(path) = exact_match(&self.deltas, text) {
            self.remove(&path);
            return Some(Finished::Complete);
        }
        if present.is_empty() {
            return None;
        }
        if text.starts_with(&present) {
            self.deltas.truncate(self.mark);
            return Some(Finished::Rest {
                from: present.len(),
            });
        }
        let trimmed = text.trim();
        if !trimmed.is_empty() && present.trim() == trimmed {
            self.deltas.truncate(self.mark);
            return Some(Finished::Complete);
        }
        if self.after_usage {
            return None;
        }
        // The agent changed the text that it streamed. The rest would come after the old
        // text, so it stays out. The deltas stay, because a sibling can own them.
        text.starts_with(&self.deltas[self.mark])
            .then_some(Finished::Complete)
    }

    /// Remove the deltas at the indices of `path`.
    fn remove(&mut self, path: &[usize]) {
        let claimed: HashSet<usize> = path.iter().copied().collect();
        let mut index = 0;
        self.deltas.retain(|_| {
            let keep = !claimed.contains(&index);
            index += 1;
            keep
        });
        self.mark = self.deltas.len();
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

/// Each finished text with all paths that said it. The state of a path can go away before
/// the answer comes, so the paths are not in [`PathState`].
#[derive(Default)]
struct FinishedTexts(HashMap<String, HashSet<Vec<String>>>);

impl FinishedTexts {
    fn insert(&mut self, path: &[String], text: &str) {
        let paths = self.0.entry(text.to_owned()).or_default();
        if !paths.contains(path) {
            paths.insert(path.to_vec());
        }
    }

    /// True when a message at `path` or below it had this text. A message can repeat only
    /// such a text. An equal text of a sibling is by chance.
    fn contains(&self, path: &[String], text: &str) -> bool {
        self.0
            .get(text)
            .is_some_and(|paths| paths.iter().any(|other| other.starts_with(path)))
    }

    /// The number of texts that `text` repeats, if it is a JSON object of texts that
    /// [`Self::contains`] finds. An agent with no text has an empty value, which does not
    /// count.
    fn repeated_values(&self, path: &[String], text: &str) -> Option<usize> {
        let object = serde_json::from_str::<Map<String, Value>>(text).ok()?;
        let mut repeated = 0;
        for value in object.values() {
            let value = value.as_str()?;
            if !value.is_empty() {
                if !self.contains(path, value) {
                    return None;
                }
                repeated += 1;
            }
        }
        (!object.is_empty()).then_some(repeated)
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
    /// The finished texts of the run.
    finished: FinishedTexts,
}

impl BranchLedger {
    /// An empty ledger for one run.
    pub(crate) fn new() -> Self {
        Self {
            paths: HashMap::new(),
            finished: FinishedTexts::default(),
        }
    }

    /// Record a `TokenDelta` that went out. An empty text has no effect.
    pub(crate) fn push(&mut self, path: &[String], text: &str) {
        if text.is_empty() {
            return;
        }
        let state = self.paths.entry(path.to_vec()).or_default();
        state.deltas.push(text.to_owned());
    }

    /// Compare a finished message with the deltas of its path. The caller skips messages
    /// with no text.
    pub(crate) fn finish(&mut self, path: &[String], text: &str, agent: Option<&str>) -> Finished {
        let mut from_below = false;
        let mut repeats_branch = false;
        for (_, below) in self.paths.iter().filter(|(other, _)| is_below(other, path)) {
            from_below = true;
            repeats_branch |= below.previous.as_ref().is_some_and(|m| m.text == text);
        }
        let state = self.paths.entry(path.to_vec()).or_default();
        let repeated_values = || self.finished.repeated_values(path, text);
        let finished = if repeats_branch {
            Finished::Answer { repeat: true }
        } else if from_below && repeated_values().is_some() {
            // This comes before the finished texts, because they hold the equal answer of
            // an earlier round of a loop. The branches are sufficient evidence, so all
            // values can be empty.
            Finished::Answer { repeat: false }
        } else if from_below && self.finished.contains(path, text) {
            Finished::Answer { repeat: true }
        } else if let Some(finished) = state.claim(text, agent) {
            finished
        } else if !state.after_usage && repeated_values() > Some(0) {
            Finished::Summary
        } else {
            Finished::Rest { from: 0 }
        };
        state.previous = Some(Message {
            text: text.to_owned(),
            agent: agent.map(str::to_owned),
            agent_updated: false,
        });
        self.finished.insert(path, text);
        finished
    }

    /// Call this after each event that is not a marker, also after a `MessageOutput`.
    pub(crate) fn note(&mut self, path: &[String], event: &AgentEvent) {
        self.paths.retain(|other, _| !is_below(other, path));
        let state = self.paths.entry(path.to_vec()).or_default();
        state.after_usage = matches!(event, AgentEvent::ModelUsage { .. });
        match event {
            AgentEvent::MessageOutput { .. } => state.mark = state.deltas.len(),
            AgentEvent::AgentUpdated { .. } => {
                state.mark = state.deltas.len();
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

/// The indices of deltas that join to exactly `text`. Other deltas can be between them,
/// because the streams of siblings with no markers are mixed. A greedy walk is not
/// sufficient, because a delta of a sibling can fit where an own delta must.
///
/// Of more than one match, this gives the one that ends first.
fn exact_match(deltas: &[String], text: &str) -> Option<Vec<usize>> {
    let mut nodes: Vec<Node> = Vec::new();
    // Offset to its first node. Offset 0 has none.
    let mut reach: BTreeMap<usize, Option<usize>> = BTreeMap::from([(0, None)]);
    for (i, delta) in deltas.iter().enumerate() {
        // Read all offsets before the first write, so one delta matches once.
        let steps: Vec<(usize, Option<usize>)> = reach
            .iter()
            .filter(|(at, _)| text[**at..].starts_with(delta.as_str()))
            .map(|(at, node)| (at + delta.len(), *node))
            .collect();
        for (to, prev) in steps {
            if let Entry::Vacant(entry) = reach.entry(to) {
                nodes.push(Node { delta: i, prev });
                entry.insert(Some(nodes.len() - 1));
            }
        }
        if let Some(&end) = reach.get(&text.len()) {
            let mut path = Vec::new();
            let mut node = end;
            while let Some(at) = node {
                path.push(nodes[at].delta);
                node = nodes[at].prev;
            }
            return Some(path);
        }
        // Keep offset 0 and the furthest offsets.
        while reach.len() > MAX_OFFSETS + 1 {
            let Some(&nearest) = reach.keys().nth(1) else {
                break;
            };
            reach.remove(&nearest);
        }
    }
    None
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
                .map_or(0, |state| state.deltas.concat().len())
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

    /// A loop runs a parallel agent two times, and its branches say the same each time.
    /// The second answer is equal to a finished text, but no branch said it.
    #[test]
    fn equal_answers_of_a_loop_both_come_out() {
        let answer = r#"{"a":"ok","b":"ok"}"#;
        let mut run = Run::new();
        for _ in 0..2 {
            for at in ["a", "b"] {
                run.d(at, "ok");
                assert_eq!(run.um(at, "ok", at), Finished::Complete);
            }
            assert_eq!(run.m("", answer, "par"), Finished::Answer { repeat: false });
        }
    }

    /// The answer is an earlier message of the branch, not its last one.
    #[test]
    fn an_answer_can_repeat_an_earlier_message() {
        let mut run = Run::new();
        assert_eq!(run.um("a", "Hello", "a"), rest(0));
        assert_eq!(run.um("a", "Bye", "a"), rest(0));
        let answer = run.m("", "Hello", "graph");
        assert_eq!(answer, Finished::Answer { repeat: true });
    }

    /// The sink of a graph is a parallel agent, and a loop runs the graph two times. The
    /// graph repeats the answer of its sink.
    #[test]
    fn a_graph_in_a_loop_repeats_the_answer_of_its_sink() {
        let answer = r#"{"a":"ok"}"#;
        let mut run = Run::new();
        for _ in 0..2 {
            assert_eq!(run.um("sink/a", "ok", "a"), rest(0));
            let sink = run.m("sink", answer, "par");
            assert_eq!(sink, Finished::Answer { repeat: false });
            let graph = run.m("", answer, "graph");
            assert_eq!(graph, Finished::Answer { repeat: true });
        }
    }

    #[test]
    fn a_workflow_answer_repeats_its_branches() {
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
    fn a_model_message_after_the_branches_is_no_answer() {
        let mut run = Run::new();
        assert_eq!(run.um("a", "Hello", "a"), rest(0));
        assert_eq!(run.um("", "Hello", "b"), rest(0));
    }

    #[test]
    fn an_agent_with_no_markers_repeats_the_previous_message() {
        let mut run = Run::with(&["hi"]);
        assert_eq!(run.um("", "hi", "sink"), Finished::Complete);
        assert_eq!(run.m("", "hi", "graph"), Finished::Complete);
        assert_eq!(run.um("", "hi", "other"), rest(0));
    }

    #[test]
    fn a_message_gives_the_text_after_its_deltas() {
        let mut run = Run::with(&["Grö", "ße"]);
        assert_eq!(run.um("", "Größe 5", "a"), rest("Größe".len()));
        assert_eq!(run.um("", "Größe 5", "a"), rest(0));
    }

    #[test]
    fn a_changed_text_of_a_custom_agent_stays_out() {
        let mut run = Run::with(&["Hello ", "world\n"]);
        assert_eq!(run.m("", "Hello world", "a"), Finished::Complete);
        run.d("", "Total ");
        run.d("", "41");
        assert_eq!(run.m("", "Total 42.", "a"), Finished::Complete);
        assert_eq!(run.um("", "Hi", "a"), rest(0));
    }

    #[test]
    fn interleaved_deltas_complete_their_messages() {
        let mut run = Run::with(&["Hel", "Wor", "lo", "ld"]);
        assert_eq!(run.um("", "Hello", "a"), Finished::Complete);
        assert_eq!(run.um("", "World", "b"), Finished::Complete);
        assert_eq!(run.um("", "World", "b"), rest(0));
    }

    #[test]
    fn an_object_of_finished_texts_is_a_summary() {
        let mut run = Run::new();
        assert_eq!(run.um("b", "ok", "a"), rest(0));
        assert_eq!(run.m("b", "{\"a\":\"ok\"}", "par"), Finished::Summary);
    }

    /// A message of a sibling or of an outer agent says nothing about this path.
    #[test]
    fn an_object_with_a_text_of_another_path_is_no_summary() {
        for other in ["a", "", "bb", "a/b"] {
            let mut run = Run::new();
            run.d(other, "ok");
            assert_eq!(run.um(other, "ok", "a"), Finished::Complete);
            assert_eq!(run.m("b", r#"{"status":"ok"}"#, "b"), rest(0), "{other:?}");
        }
    }

    #[test]
    fn an_object_with_only_empty_texts_is_no_summary() {
        for text in [r#"{"error":""}"#, r#"{"a":"","b":""}"#] {
            let mut run = Run::with(&["Hello"]);
            assert_eq!(run.um("", "Hello", "a"), Finished::Complete);
            run.updated("");
            assert_eq!(run.m("", text, "b"), rest(0), "{text}");
        }
    }

    /// The branches show that the message is an answer. A loop gives two answers.
    #[test]
    fn an_answer_with_only_empty_texts_is_an_answer() {
        let mut run = Run::new();
        for _ in 0..2 {
            for at in ["a", "b"] {
                run.updated(at);
                run.u(at);
            }
            let answer = run.m("", r#"{"a":"","b":""}"#, "par");
            assert_eq!(answer, Finished::Answer { repeat: false });
        }
    }

    /// The wrapper agent `w` has a branch, but only its sibling said `ok`.
    #[test]
    fn a_text_of_a_sibling_is_no_answer() {
        for text in ["ok", r#"{"status":"ok"}"#] {
            let mut run = Run::new();
            assert_eq!(run.um("a", "ok", "a"), rest(0));
            assert_eq!(run.um("w/c", "draft", "c"), rest(0));
            assert_eq!(run.m("w", text, "w"), rest(0), "{text}");
        }
    }

    /// The nested agent `p` and its sibling `q` say the same. Each order must keep the path
    /// of `p`, and a loop runs them two times.
    #[test]
    fn an_equal_text_of_a_sibling_does_not_hide_an_answer() {
        for order in [["p/a", "q"], ["q", "p/a"]] {
            let mut run = Run::new();
            for _ in 0..2 {
                for at in order {
                    run.d(at, "ok");
                    assert_eq!(run.um(at, "ok", "x"), Finished::Complete);
                }
                let nested = run.m("p", r#"{"a":"ok"}"#, "p");
                assert_eq!(nested, Finished::Answer { repeat: false }, "{order:?}");
                let outer = run.m("", r#"{"p":"{\"a\":\"ok\"}","q":"ok"}"#, "par");
                assert_eq!(outer, Finished::Answer { repeat: false }, "{order:?}");
            }
        }
    }

    /// The event at `b/x` removes the state of `b/x/y`, but the text stays finished.
    #[test]
    fn a_text_of_a_removed_state_is_part_of_an_answer() {
        for (text, repeat) in [("ok", true), (r#"{"x":"ok"}"#, false)] {
            let mut run = Run::new();
            assert_eq!(run.um("b/x/y", "ok", "y"), rest(0));
            run.turn("b/x");
            assert_eq!(run.m("b", text, "b"), Finished::Answer { repeat }, "{text}");
        }
    }

    /// A sequence runs an agent and then a workflow agent at the same path.
    #[test]
    fn an_answer_after_an_agent_of_the_same_path_is_an_answer() {
        for (text, repeat) in [("ok", true), (r#"{"sink":"ok"}"#, false)] {
            for at in ["", "s"] {
                let mut run = Run::new();
                assert_eq!(run.um(at, "ok", "first"), rest(0));
                run.updated(at);
                let sink = format!("{at}/sink");
                assert_eq!(run.um(&sink, "ok", "sink"), rest(0));
                assert_eq!(run.m(at, text, "flow"), Finished::Answer { repeat });
            }
        }
    }

    #[test]
    fn an_equal_text_is_stored_one_time_for_each_path() {
        let mut run = Run::new();
        for at in ["a", "b", "a", "b"] {
            run.um(at, "ok", at);
        }
        assert_eq!(run.0.finished.0.len(), 1);
        assert_eq!(run.0.finished.0["ok"].len(), 2);
    }

    #[test]
    fn a_text_with_no_deltas_comes_out() {
        let mut run = Run::new();
        assert_eq!(run.um("a", "ok", "a"), rest(0));
        assert_eq!(run.m("a", "done", "w"), rest(0));
    }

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
    fn mixed_multi_byte_texts_are_complete() {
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

    /// The text `bb` starts with the delta that the message `€` did not claim, but all of it
    /// went out.
    #[test]
    fn a_mixed_text_with_equal_deltas_is_complete() {
        let mut run = Run::with(&["b", "€", "b"]);
        assert_eq!(run.um("", "€", "a"), Finished::Complete);
        assert_eq!(run.um("", "bb", "b"), Finished::Complete);
        assert_eq!(run.unclaimed(), 0);
    }

    // Runs of one path.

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
        assert_eq!(run.m("", "hi", None), rest(0));
    }

    #[test]
    fn an_empty_delta_is_ignored() {
        let mut run = Run::new();
        run.d("a", "");
        assert!(run.0.paths[&path("a")].deltas.is_empty());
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
    fn a_trimmed_text_after_a_usage_is_complete() {
        let mut run = Run::with(&["Hello "]);
        assert_eq!(run.um("", "Hello", "w"), Finished::Complete);
        assert_eq!(run.unclaimed(), 0);
    }

    /// A cut can remove the white space at the end of a model message.
    #[test]
    fn missing_white_space_at_the_end_comes_out() {
        let mut run = Run::with(&["Hello"]);
        assert_eq!(run.um("", "Hello\n", "a"), rest(5));
    }

    #[test]
    fn a_blank_message_does_not_count_as_trimmed() {
        assert_eq!(Run::new().m("", "\n", "a"), rest(0));
        assert_eq!(Run::with(&[" "]).m("", "\n", "a"), rest(0));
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

    /// The short message of a wrapper agent must not take the deltas of its sibling.
    #[test]
    fn a_wrapper_message_leaves_the_deltas_of_a_sibling() {
        let mut run = Run::with(&["See", " the log"]);
        assert_eq!(run.um("", "See x", "w"), rest(0));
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

    /// The old deltas also count if an event of a sibling comes between the usage and the
    /// message.
    #[test]
    fn old_deltas_count_after_a_call() {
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
    /// looks like a model message.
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

    /// Old deltas that no message claimed do not hide the message of a wrapper agent.
    #[test]
    fn old_deltas_do_not_hide_a_wrapper_message() {
        let mut run = Run::with(&["Checking the balance..."]);
        run.updated("");
        assert_eq!(run.um("", "Safe answer.", "b"), rest(0));

        let mut run = Run::with(&["A long draft answer"]);
        assert_eq!(run.m("", "Final.", "a"), rest(0));
        run.updated("");
        assert_eq!(run.um("", "Safe answer.", "b"), rest(0));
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

    /// The draft of a changed message must not hide or repeat the messages after it.
    #[test]
    fn a_draft_does_not_change_the_next_messages() {
        let mut run = Run::with(&["A long ", "draft"]);
        assert_eq!(run.m("", "Final.", "a"), rest(0));
        for (deltas, text, agent) in [(["Hel", "lo"], "Hello", "b"), (["Wor", "ld"], "World", "c")]
        {
            run.updated("");
            for delta in deltas {
                run.d("", delta);
            }
            assert_eq!(run.m("", text, agent), Finished::Complete);
        }
    }

    #[test]
    fn a_merge_with_no_usage_is_complete() {
        let mut run = Run::with(&["Hel", "Wor", "lo"]);
        assert_eq!(run.m("", "Hello", "a"), Finished::Complete);
        run.d("", "ld");
        assert_eq!(run.m("", "World", "b"), Finished::Complete);
        assert_eq!(run.unclaimed(), 0);
    }

    /// A response with only a call has no message. The next message can be from a custom
    /// agent that changed its text.
    #[test]
    fn a_changed_text_after_a_tool_round_is_not_lost() {
        for (deltas, text, expected) in [
            (&["A long draft answer"][..], "Final.", rest(0)),
            (&["{\"answer\":", "\"Paris\"}"][..], "Paris", rest(0)),
            (&["Not now."][..], "No.", rest(0)),
            (&["Hello\n\n\n"][..], "Hello", Finished::Complete),
            (&["Total ", "41"][..], "Total 42.", Finished::Complete),
        ] {
            let mut run = Run::new();
            run.u("");
            run.call("");
            for delta in deltas {
                run.d("", delta);
            }
            assert_eq!(run.m("", text, "a"), expected, "{text}");
            run.updated("");
            assert_eq!(run.um("", "Bye", "b"), rest(0), "after {text}");
        }
    }

    // The exact match.

    #[test]
    fn matching_is_not_greedy() {
        let mut run = Run::with(&[" a", " an", " apple"]);
        assert_eq!(run.um("", " an apple", None), Finished::Complete);
    }

    #[test]
    fn three_branches() {
        let mut run = Run::with(&["Rent ", "Food ", "Fuel ", "is paid", "is due", "is low"]);
        for text in ["Rent is paid", "Food is due", "Fuel is low"] {
            assert_eq!(run.um("", text, None), Finished::Complete, "{text}");
        }
    }

    #[test]
    fn offset_zero_stays_reachable() {
        let mut run = Run::with(&["-"; 70]);
        let text = format!("{}x", "-".repeat(70));
        run.d("", &text);
        assert_eq!(run.um("", &text, None), Finished::Complete);
    }

    /// The text has more reachable offsets than the matching keeps.
    #[test]
    fn a_long_message_keeps_the_furthest_offsets() {
        let mut run = Run::with(&["b"]);
        for _ in 0..100 {
            run.d("", "a");
        }
        assert_eq!(run.um("", &"a".repeat(100), None), Finished::Complete);
        assert_eq!(run.unclaimed(), 1);
    }

    /// The present deltas come before an equal older delta.
    #[test]
    fn the_present_deltas_come_first() {
        let mut run = Run::with(&["a", "b"]);
        run.updated("");
        run.d("", "a");
        assert_eq!(run.um("", "a", None), Finished::Complete);
        assert_eq!(run.um("", "ab", None), Finished::Complete);
    }

    /// The deltas of a changed message stay, but the next message starts after them.
    #[test]
    fn each_message_has_its_own_first_delta() {
        let mut run = Run::with(&["Total ", "41"]);
        assert_eq!(run.m("", "Total 42.", "a"), Finished::Complete);
        run.d("", "Next ");
        run.d("", "5");
        assert_eq!(run.m("", "Next 6.", "a"), Finished::Complete);
    }

    #[test]
    fn the_match_ends_first() {
        let mut run = Run::with(&["a", "b", "a"]);
        assert_eq!(run.um("", "a", None), Finished::Complete);
        assert_eq!(run.um("", "ba", None), Finished::Complete);
    }

    /// The documented limit: the match takes the first `ok`, which is from a sibling.
    #[test]
    fn an_equal_delta_of_a_sibling_can_give_a_repeat() {
        let mut run = Run::with(&["ok", " x", "ok"]);
        assert_eq!(run.um("", "ok", None), Finished::Complete);
        assert_eq!(run.um("", "ok x", None), rest(0));
    }

    /// The documented limit: a sibling streams, and a custom agent sends a message with no
    /// deltas and no usage. The end of that message stays missing.
    #[test]
    fn a_first_delta_of_a_sibling_hides_a_custom_message() {
        let mut run = Run::with(&["The", " cat"]);
        assert_eq!(run.m("", "The end", "w"), Finished::Complete);
        assert_eq!(run.um("", "The cat", "a"), Finished::Complete);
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

    /// The next event of a stream.
    #[derive(Debug)]
    enum Step {
        Delta(String),
        Usage,
        Message(String),
        ToolCall,
        Turn,
    }

    /// The agents of a merge with no markers.
    #[derive(Clone, Copy, Debug)]
    struct Merge {
        /// Each agent has its own characters, so no delta fits in the text of a sibling.
        distinct: bool,
        /// Some agents send no `ModelUsage`.
        custom: bool,
        /// Some messages have no deltas. The `ModelUsage` then comes directly before each
        /// message, because the first delta of a sibling can hide a custom message.
        quiet: bool,
    }

    /// The events of one agent.
    fn random_agent(rng: &mut Lcg, merge: Merge, agent: usize) -> VecDeque<Step> {
        const SHARED: [&str; 6] = ["the", "a", "an", "log", "€", "é"];
        const DISTINCT: [[char; 3]; 3] = [['a', 'b', 'ä'], ['c', 'd', 'é'], ['e', 'f', '€']];
        let has_usage = !merge.custom || rng.below(2) == 0;
        let mut steps = VecDeque::new();
        for _ in 0..1 + rng.below(3) {
            let text = if merge.distinct {
                (0..1 + rng.below(12))
                    .map(|_| DISTINCT[agent][rng.below(3)])
                    .collect()
            } else {
                random_text(rng, &SHARED, 5)
            };
            if !merge.quiet || rng.below(3) != 0 {
                steps.extend(
                    random_chunks(rng, &text)
                        .into_iter()
                        .map(|chunk| Step::Delta(chunk.to_owned())),
                );
            }
            if has_usage {
                steps.push_back(Step::Usage);
            }
            steps.push_back(Step::Message(text));
            if rng.below(3) == 0 {
                steps.push_back(Step::ToolCall);
            }
            // A response with only one or two calls.
            if has_usage && rng.below(4) == 0 {
                steps.extend([Step::Usage, Step::ToolCall]);
                if rng.below(2) == 0 {
                    steps.push_back(Step::ToolCall);
                }
            }
        }
        steps
    }

    /// The result of a random merge.
    struct Merged {
        /// Messages of which a part came again.
        repeats: usize,
        messages: usize,
        /// The characters of the messages that did not go out.
        lost: String,
        log: String,
    }

    fn random_merge(rng: &mut Lcg, merge: Merge) -> Merged {
        let mut agents: Vec<_> = (0..2 + rng.below(2))
            .map(|agent| random_agent(rng, merge, agent))
            .collect();
        let mut run = Run::new();
        let mut log = Vec::new();
        let (mut repeats, mut messages) = (0, 0);
        let (mut said, mut sent) = (String::new(), String::new());
        loop {
            let live: Vec<usize> = (0..agents.len())
                .filter(|&i| !agents[i].is_empty())
                .collect();
            if live.is_empty() {
                break;
            }
            let i = live[rng.below(live.len())];
            loop {
                let step = agents[i].pop_front();
                log.push(format!("{i}:{step:?}"));
                match step {
                    Some(Step::Delta(chunk)) => {
                        run.d("", &chunk);
                        sent.push_str(&chunk);
                    }
                    Some(Step::Usage) => {
                        run.u("");
                        if merge.quiet {
                            continue;
                        }
                    }
                    Some(Step::Message(text)) => {
                        messages += 1;
                        said.push_str(&text);
                        match run.m("", &text, ["a", "b", "c"][i]) {
                            Finished::Complete => {}
                            Finished::Rest { from } => {
                                repeats += 1;
                                sent.push_str(&text[from..]);
                            }
                            other => panic!("{other:?} for {text:?}"),
                        }
                    }
                    Some(Step::ToolCall) => run.call(""),
                    Some(Step::Turn) => run.turn(""),
                    None => {}
                }
                break;
            }
        }
        let mut sent_chars: HashMap<char, usize> = HashMap::new();
        for sent in sent.chars() {
            *sent_chars.entry(sent).or_default() += 1;
        }
        let lost = said
            .chars()
            .filter(|said| match sent_chars.get_mut(said) {
                Some(left) if *left > 0 => {
                    *left -= 1;
                    false
                }
                _ => true,
            })
            .collect();
        Merged {
            repeats,
            messages,
            lost,
            log: log.join(" "),
        }
    }

    #[test]
    fn random_merges_with_distinct_texts_repeat_nothing() {
        let mut rng = Lcg(1135);
        for custom in [false, true] {
            for _ in 0..20_000 {
                let merge = Merge {
                    distinct: true,
                    custom,
                    quiet: false,
                };
                let merged = random_merge(&mut rng, merge);
                assert_eq!(merged.repeats, 0, "{}", merged.log);
                assert_eq!(merged.lost, "", "{}", merged.log);
            }
        }
    }

    /// Equal deltas of siblings can make a text come again, but seldom. They must not hide
    /// a text.
    ///
    /// `lost` compares the character counts of the full run, so a repeat can hide a loss
    /// here. `random_merges_with_distinct_texts_repeat_nothing` has the strong check.
    #[test]
    fn random_merges_with_equal_texts_lose_nothing() {
        let mut rng = Lcg(1135);
        // In a quiet merge, a third of the messages has no deltas and comes out in full.
        for (custom, quiet, max_percent) in [(false, false, 2), (true, false, 2), (false, true, 36)]
        {
            let (mut repeats, mut messages) = (0, 0);
            for _ in 0..20_000 {
                let merge = Merge {
                    distinct: false,
                    custom,
                    quiet,
                };
                let merged = random_merge(&mut rng, merge);
                assert_eq!(merged.lost, "", "{}", merged.log);
                repeats += merged.repeats;
                messages += merged.messages;
            }
            assert!(
                repeats * 100 < messages * max_percent,
                "custom {custom}, quiet {quiet}: {repeats} of {messages}"
            );
        }
    }

    /// A branch of the cut test.
    struct Branch {
        at: &'static str,
        /// The responses that the branch did not start.
        left: usize,
        /// The rest of the events of the present response.
        steps: VecDeque<Step>,
        /// The text of the present response that a client got.
        sent: String,
    }

    /// The events of one model response. `last` permits a response that fails before its
    /// message.
    fn random_response(rng: &mut Lcg, finished: &[(&str, String)], last: bool) -> VecDeque<Step> {
        const WORDS: [&str; 5] = ["the", "a", "ä", "€", "ok"];
        match rng.below(8) {
            0 => return [Step::Usage, Step::ToolCall].into(),
            1 => return [Step::Usage, Step::Turn].into(),
            _ => {}
        }
        let text = if !finished.is_empty() && rng.below(3) == 0 {
            let (_, value) = &finished[rng.below(finished.len())];
            serde_json::json!({ "k": value }).to_string()
        } else {
            random_text(rng, &WORDS, 3)
        };
        let mut steps = VecDeque::new();
        for chunk in random_chunks(rng, &text) {
            if rng.below(6) == 0 {
                steps.push_back(Step::Delta(String::new()));
            }
            steps.push_back(Step::Delta(chunk.to_owned()));
        }
        if last && rng.below(4) == 0 {
            return steps;
        }
        steps.extend([Step::Usage, Step::Message(text)]);
        if rng.below(3) == 0 {
            steps.push_back(Step::ToolCall);
        }
        steps
    }

    /// Model agents run in branches, and a cut removes all later deltas. A client must
    /// get exactly the text of each message. The branches run two times, as in a loop.
    #[test]
    fn random_branches_with_a_cut_give_the_exact_text() {
        const PATHS: [&str; 4] = ["g/a", "g/b", "c", "d"];
        let mut rng = Lcg(1135);
        for round in 0..20_000 {
            let mut run = Run::new();
            let mut finished: Vec<(&str, String)> = Vec::new();
            let mut events_to_cut = rng.below(120);
            for _ in 0..2 {
                let mut branches: Vec<Branch> = PATHS[..2 + rng.below(3)]
                    .iter()
                    .map(|at| Branch {
                        at,
                        left: 1 + rng.below(3),
                        steps: VecDeque::new(),
                        sent: String::new(),
                    })
                    .collect();
                for branch in &branches {
                    run.updated(branch.at);
                }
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
                        branch.steps = random_response(&mut rng, &finished, branch.left == 0);
                        branch.sent.clear();
                    }
                    match branch.steps.pop_front() {
                        Some(Step::Delta(_)) if events_to_cut == 0 => {}
                        Some(Step::Delta(chunk)) => {
                            run.d(branch.at, &chunk);
                            branch.sent.push_str(&chunk);
                        }
                        Some(Step::Usage) => run.u(branch.at),
                        Some(Step::ToolCall) => run.call(branch.at),
                        Some(Step::Turn) => run.turn(branch.at),
                        Some(Step::Message(text)) => {
                            match run.m(branch.at, &text, "model") {
                                Finished::Complete => {}
                                Finished::Rest { from } => branch.sent.push_str(&text[from..]),
                                other => panic!("round {round}: {other:?} for {text:?}"),
                            }
                            assert_eq!(branch.sent, text, "round {round}");
                            finished.push((branch.at, text));
                        }
                        None => unreachable!("a response has steps"),
                    }
                    events_to_cut = events_to_cut.saturating_sub(1);
                }
                // The answers of a nested and of the outer parallel agent, then an object
                // from an agent with no markers.
                let answer = |at: &str, key: &str| {
                    // An agent repeats only texts at its path or below it.
                    let mut own = finished
                        .iter()
                        .rev()
                        .filter(|(from, _)| from.starts_with(at));
                    let text = own.next().map_or("", |(_, text)| text);
                    serde_json::json!({ key: text }).to_string()
                };
                for (at, key) in [("g", "a"), ("", "g")] {
                    let answer = run.m(at, &answer(at, key), "par");
                    assert!(matches!(answer, Finished::Answer { .. }), "{answer:?}");
                }
                run.updated("");
                // With no message in the run, the value is empty, so nothing repeats.
                let expected = if finished.is_empty() {
                    rest(0)
                } else {
                    Finished::Summary
                };
                assert_eq!(run.m("", &answer("", "w"), "w"), expected);
            }
        }
    }
}
