//! Finds the part of a finished message that did not go out as text deltas.
//!
//! After a cancel or a timeout, the workflow agents yield no deltas. They continue to
//! yield finished messages with the full content. Events have no branch tag, so
//! [`DeltaLedger`] connects deltas to messages by their text.
//!
//! # Limits
//!
//! - After a cut, a delta of a sibling branch can be equal to the next words of a
//!   message. If the delta of that message did not come out, these words count as sent.
//! - After a cut, two branches that streamed equal deltas in a mixed order can get a
//!   part of a text again.
//! - A custom agent that sends no `ModelUsage` can change the start of its text after it
//!   streamed. The full message then comes after the deltas, also in a normal run. White
//!   space at the ends does not count as a change. With a `ModelUsage`, this occurs only
//!   if the message is longer than all unclaimed deltas.
//! - In a normal run, the changed part of a custom message can stay missing. An example
//!   is the text `Total 42.` after the deltas `Total ` and `41`.
//! - A custom agent can leave deltas that no message claims. A wrapper agent can then
//!   forward a `ModelUsage` and a message with no deltas. That message can stay missing,
//!   also in a normal run.
//! - In a normal run, a wrapper agent can forward a `ModelUsage` and a message with no
//!   deltas. If the run streamed text, and the text of the message is equal to an earlier
//!   finished text, it does not go out again.
//! - A custom message can be equal to a delta of a sibling. The message of the sibling
//!   can then come out again after its deltas. The answer of a nested workflow agent can
//!   do the same after a model response with no message, if siblings stream.
//! - A `GraphAgent` and its sink agent can have the same name. The answer then comes two
//!   times.
//! - Two custom branches of a `ParallelAgent` can send equal texts with no
//!   `ModelUsage`, one directly after the other. The second text does not go out.
//! - After a cut, a workflow answer that comes directly after a model response with no
//!   message can go out again.
//! - A consumer reads the cut signal when it maps an event. It can map the events late,
//!   for example for a slow client. A run that ended in time then counts as cut if the
//!   deadline passed, and some equal text of parallel branches can come again.
//! - A delta that no message claims stays in memory until the run ends.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use paigasus_helikon_core::AgentEvent;
use serde_json::{Map, Value};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// The number of offsets, after offset 0, that the matching keeps. The limit makes
/// the cost linear in the number of deltas.
const MAX_OFFSETS: usize = 64;

/// Says if a run can have skipped deltas.
///
/// The answer can be true too early. For `TokioRunner` it is never true too late: the
/// runner fires the caller token for each cut except its deadline, and it starts its
/// timer after this signal takes the start time.
#[derive(Debug, Clone)]
pub(crate) struct CutSignal {
    /// The token of the caller.
    cancel: Option<CancellationToken>,
    /// The time when the run times out.
    deadline: Option<Instant>,
}

impl CutSignal {
    /// Call this before `run_streamed`, so that the deadline is not after the deadline
    /// of the runner. A `timeout` that overflows the clock gives no deadline.
    pub(crate) fn new(cancel: CancellationToken, timeout: Option<Duration>) -> Self {
        Self {
            cancel: Some(cancel),
            deadline: timeout.and_then(|timeout| Instant::now().checked_add(timeout)),
        }
    }

    /// A signal for a run that nothing can cut.
    #[cfg_attr(not(feature = "ag-ui"), allow(dead_code))]
    pub(crate) fn never() -> Self {
        Self {
            cancel: None,
            deadline: None,
        }
    }

    /// True when the token fired or the deadline passed.
    pub(crate) fn may_be_cut(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
            || self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
    }
}

/// The part of a finished message that did not go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finished {
    /// Nothing is missing.
    Complete,
    /// The text from byte `from` did not go out. `tag` names a message that holds only
    /// the text before `from`, so the consumer can continue that message.
    Rest {
        /// The first byte that did not go out.
        from: usize,
        /// The message to continue.
        tag: Option<u32>,
    },
    /// A workflow agent repeats finished texts as a JSON object.
    Summary,
}

/// A text delta that no finished message has claimed.
struct Delta {
    /// The text of the delta.
    text: String,
    /// The message that carried the delta.
    tag: u32,
    /// True after a partial match used the delta. It then serves only a full match, so
    /// the next message of the same branch does not lose a word that repeats.
    marked: bool,
}

/// One step of a path through the deltas. A node never changes, so a later delta
/// cannot change a path that exists.
struct Node {
    /// The index of the delta of this step.
    delta: usize,
    /// The node before this step.
    prev: Option<usize>,
}

/// The last finished message with text.
struct Message {
    /// The full text.
    text: String,
    /// The agent that the message names.
    agent: Option<String>,
}

/// Keeps the text deltas that no finished message has claimed, and compares each
/// finished message with them. It does no I/O.
pub(crate) struct DeltaLedger {
    /// Says if deltas can be missing.
    cut: CutSignal,
    /// The unclaimed deltas, in arrival order.
    deltas: Vec<Delta>,
    /// The number of text bytes that each message carried.
    tag_bytes: HashMap<u32, usize>,
    /// True after the first delta with text.
    streamed: bool,
    /// True when the last event was a `ModelUsage`. Core sends it directly before each
    /// message of a model. The next message can still be from a workflow agent, because
    /// a model response can have no message. A custom agent can forward a usage and a
    /// message of an inner model.
    after_usage: bool,
    /// True when an `AgentUpdated` came since the previous message.
    agent_updated: bool,
    /// The previous finished message.
    previous: Option<Message>,
    /// The texts of all finished messages.
    finished: HashSet<String>,
}

impl DeltaLedger {
    /// An empty ledger for one run.
    pub(crate) fn new(cut: CutSignal) -> Self {
        Self {
            cut,
            deltas: Vec::new(),
            tag_bytes: HashMap::new(),
            streamed: false,
            after_usage: false,
            agent_updated: false,
            previous: None,
            finished: HashSet::new(),
        }
    }

    /// See [`CutSignal::may_be_cut`].
    pub(crate) fn may_be_cut(&self) -> bool {
        self.cut.may_be_cut()
    }

    /// True after the first `push` with text.
    #[cfg_attr(not(feature = "a2a"), allow(dead_code))]
    pub(crate) fn streamed(&self) -> bool {
        self.streamed
    }

    /// Record a `TokenDelta` that went out in message `tag`. An empty text has no
    /// effect.
    pub(crate) fn push(&mut self, text: &str, tag: u32) {
        if text.is_empty() {
            return;
        }
        self.streamed = true;
        self.appended(tag, text.len());
        self.deltas.push(Delta {
            text: text.to_owned(),
            tag,
            marked: false,
        });
    }

    /// Record `len` bytes of text that went out in message `tag`. The consumer calls
    /// this for text that it takes from a finished item.
    pub(crate) fn appended(&mut self, tag: u32, len: usize) {
        *self.tag_bytes.entry(tag).or_default() += len;
    }

    /// The number of text bytes of message `tag`.
    #[cfg(all(test, feature = "ag-ui"))]
    pub(crate) fn tag_bytes(&self, tag: u32) -> usize {
        self.tag_bytes.get(&tag).copied().unwrap_or_default()
    }

    /// Match a finished message with text. The caller skips messages with no text.
    pub(crate) fn finish(&mut self, text: &str, agent: Option<&str>) -> Finished {
        let finished = if self.after_usage {
            self.finish_model(text)
        } else {
            self.finish_other(text, agent)
        };
        self.agent_updated = false;
        self.previous = Some(Message {
            text: text.to_owned(),
            agent: agent.map(str::to_owned),
        });
        self.finished.insert(text.to_owned());
        finished
    }

    /// The answer for a message directly after a `ModelUsage`. With no cut, the text of
    /// a model message is the join of its deltas. So the ledger then holds at least as
    /// many bytes as the text has.
    ///
    /// If it holds fewer, the message had no deltas. A runner can yield none. A wrapper
    /// agent can forward only the usage and the message. A model response with no text
    /// and no call gives a usage and no message, so the message can also be the answer
    /// of a workflow agent. That answer repeats finished texts.
    fn finish_model(&mut self, text: &str) -> Finished {
        let whole = !self.may_be_cut();
        if whole && self.unclaimed() >= text.len() {
            // The match can be partial, because a sibling can take an equal delta.
            self.claim(text);
            return Finished::Complete;
        }
        if whole && self.streamed {
            // An `AgentUpdated` or other messages can come between a text and its repeat.
            if self.finished.contains(text) {
                return Finished::Complete;
            }
            if self.is_summary(text) {
                return Finished::Summary;
            }
        }
        self.claim(text)
    }

    /// The answer for a message of a workflow agent or a custom agent.
    fn finish_other(&mut self, text: &str, agent: Option<&str>) -> Finished {
        // This comes before each match, because an equal delta can be from a sibling.
        if self.repeats_previous(text, agent) {
            return Finished::Complete;
        }
        let whole = !self.may_be_cut();
        if whole && self.is_trimmed_stream(text) {
            self.deltas.clear();
            return Finished::Complete;
        }
        if self.is_summary(text) && self.match_deltas(text).0 < text.len() {
            return Finished::Summary;
        }
        let unclaimed = self.unclaimed();
        match self.claim(text) {
            // The agent changed the text that it streamed. The rest would come after the
            // old text, so it stays out.
            Finished::Rest { from, .. } if whole && 0 < from && from < unclaimed => {
                Finished::Complete
            }
            finished => finished,
        }
    }

    /// Call this after each event of the run, also after a `MessageOutput`.
    pub(crate) fn note(&mut self, ev: &AgentEvent) {
        self.after_usage = matches!(ev, AgentEvent::ModelUsage { .. });
        self.agent_updated |= matches!(ev, AgentEvent::AgentUpdated { .. });
    }

    /// True when a `GraphAgent` with one sink repeats the message of the sink. The
    /// message names an agent that the previous message does not name, and no
    /// `AgentUpdated` came between them. A sequence sends `AgentUpdated`, so equal texts
    /// of its agents both go out.
    fn repeats_previous(&self, text: &str, agent: Option<&str>) -> bool {
        !self.agent_updated
            && agent.is_some()
            && self
                .previous
                .as_ref()
                .is_some_and(|previous| previous.text == text && previous.agent.as_deref() != agent)
    }

    /// True when `text` is a JSON object of finished texts. An agent with no text has an
    /// empty value.
    fn is_summary(&self, text: &str) -> bool {
        serde_json::from_str::<Map<String, Value>>(text).is_ok_and(|object| {
            !object.is_empty()
                && object.values().all(|value| {
                    value
                        .as_str()
                        .is_some_and(|value| value.is_empty() || self.finished.contains(value))
                })
        })
    }

    /// True when `text` is the join of all deltas, apart from white space at the ends.
    fn is_trimmed_stream(&self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() || self.unclaimed() < text.len() {
            return false;
        }
        let all: String = self
            .deltas
            .iter()
            .map(|delta| delta.text.as_str())
            .collect();
        all.trim() == text
    }

    /// The number of bytes of all deltas in the ledger, marked or not.
    fn unclaimed(&self) -> usize {
        self.deltas.iter().map(|delta| delta.text.len()).sum()
    }

    /// Compare `text` with the deltas. A full match removes its deltas. A partial match
    /// keeps them, because they can belong to a sibling that starts with the same
    /// words.
    fn claim(&mut self, text: &str) -> Finished {
        let (from, path) = self.match_deltas(text);
        if from == text.len() {
            self.remove(&path);
            return Finished::Complete;
        }
        let tag = path
            .first()
            .map(|&i| self.deltas[i].tag)
            .filter(|tag| path.iter().all(|&i| self.deltas[i].tag == *tag))
            .filter(|tag| self.tag_bytes.get(tag) == Some(&from));
        for i in path {
            self.deltas[i].marked = true;
        }
        Finished::Rest { from, tag }
    }

    /// The match of `text`: its length, and the indices of its deltas. Marked deltas
    /// count only when they help to give the full text.
    fn match_deltas(&self, text: &str) -> (usize, Vec<usize>) {
        // The usual case of one agent. It needs no memory for the paths.
        let left = self
            .deltas
            .iter()
            .try_fold(text, |left, delta| left.strip_prefix(delta.text.as_str()));
        if left == Some("") {
            return (text.len(), (0..self.deltas.len()).collect());
        }
        if self.deltas.iter().any(|delta| delta.marked) {
            let all = self.longest_prefix(text, true);
            if all.0 == text.len() {
                return all;
            }
        }
        self.longest_prefix(text, false)
    }

    /// The longest prefix of `text` that is the join of a subsequence of the deltas.
    /// Other branches can put deltas between those of one message. A greedy walk is
    /// not sufficient, because a delta of a sibling can fit where an own delta must.
    fn longest_prefix(&self, text: &str, with_marked: bool) -> (usize, Vec<usize>) {
        let mut nodes: Vec<Node> = Vec::new();
        // Offset to its last node. Offset 0 has none.
        let mut reach: BTreeMap<usize, Option<usize>> = BTreeMap::from([(0, None)]);
        for (i, delta) in self.deltas.iter().enumerate() {
            if delta.marked && !with_marked {
                continue;
            }
            // Read all offsets before the first write, so one delta matches once.
            let steps: Vec<(usize, Option<usize>)> = reach
                .iter()
                .filter(|(at, _)| text[**at..].starts_with(delta.text.as_str()))
                .map(|(at, node)| (at + delta.text.len(), *node))
                .collect();
            for (to, prev) in steps {
                nodes.push(Node { delta: i, prev });
                reach.insert(to, Some(nodes.len() - 1));
            }
            // Keep offset 0 and the furthest offsets.
            while reach.len() > MAX_OFFSETS + 1 {
                let Some(&nearest) = reach.keys().nth(1) else {
                    break;
                };
                reach.remove(&nearest);
            }
        }
        let (len, mut node) = reach.pop_last().unwrap_or((0, None));
        let mut path = Vec::new();
        while let Some(at) = node {
            path.push(nodes[at].delta);
            node = nodes[at].prev;
        }
        (len, path)
    }

    /// Drop the deltas at the indices of `path`.
    fn remove(&mut self, path: &[usize]) {
        let claimed: HashSet<usize> = path.iter().copied().collect();
        let mut index = 0;
        self.deltas.retain(|_| {
            let keep = !claimed.contains(&index);
            index += 1;
            keep
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paigasus_helikon_core::TokenUsage;
    use std::collections::VecDeque;

    fn cut() -> CutSignal {
        let token = CancellationToken::new();
        token.cancel();
        CutSignal::new(token, None)
    }

    fn never() -> CutSignal {
        CutSignal::never()
    }

    fn usage(ledger: &mut DeltaLedger) {
        ledger.note(&AgentEvent::ModelUsage {
            usage: TokenUsage::default(),
        });
    }

    /// The consumer calls this after each finished message.
    fn output(ledger: &mut DeltaLedger) {
        ledger.note(&AgentEvent::MessageOutput {
            item: paigasus_helikon_core::Item::AssistantMessage {
                content: Vec::new(),
                agent: None,
            },
        });
    }

    fn agent_updated(ledger: &mut DeltaLedger) {
        ledger.note(&AgentEvent::AgentUpdated {
            agent: "b".to_owned(),
        });
    }

    fn feed(ledger: &mut DeltaLedger, deltas: &[(&str, u32)]) {
        for (text, tag) in deltas {
            ledger.push(text, *tag);
        }
    }

    /// A cut ledger that got `deltas`, all in message 0.
    fn cut_with(deltas: &[&str]) -> DeltaLedger {
        let mut ledger = DeltaLedger::new(cut());
        for delta in deltas {
            ledger.push(delta, 0);
        }
        ledger
    }

    fn rest(from: usize, tag: Option<u32>) -> Finished {
        Finished::Rest { from, tag }
    }

    #[test]
    fn interleaved_messages_are_complete() {
        let mut ledger = cut_with(&["Hel", "Wor", "lo", "ld"]);
        assert_eq!(ledger.finish("Hello", None), Finished::Complete);
        assert_eq!(ledger.finish("World", None), Finished::Complete);
    }

    #[test]
    fn a_cut_message_gives_the_rest() {
        let mut ledger = DeltaLedger::new(cut());
        feed(&mut ledger, &[("Wor", 3)]);
        assert_eq!(ledger.finish("World", None), rest(3, Some(3)));
    }

    #[test]
    fn a_sibling_text_does_not_count() {
        let mut ledger = cut_with(&["Hel"]);
        assert_eq!(ledger.finish("World", None), rest(0, None));
    }

    #[test]
    fn a_mixed_message_has_no_tag() {
        let mut ledger = cut_with(&["Hel", "Wor"]);
        assert_eq!(ledger.finish("World", None), rest(3, None));
    }

    #[test]
    fn matching_is_not_greedy() {
        let mut ledger = cut_with(&[" a", " an", " apple"]);
        assert_eq!(ledger.finish(" an apple", None), Finished::Complete);
    }

    #[test]
    fn one_delta_matches_once() {
        let mut ledger = cut_with(&["a"]);
        assert_eq!(ledger.finish("aa", None), rest(1, Some(0)));
    }

    #[test]
    fn three_branches() {
        let mut ledger = cut_with(&["Rent ", "Food ", "Fuel ", "is paid", "is due", "is low"]);
        assert_eq!(ledger.finish("Rent is paid", None), Finished::Complete);
        assert_eq!(ledger.finish("Food is due", None), Finished::Complete);
        assert_eq!(ledger.finish("Fuel is low", None), Finished::Complete);
    }

    #[test]
    fn a_partial_match_leaves_the_deltas_for_the_sibling() {
        let mut ledger = cut_with(&["The", " dog"]);
        assert_eq!(ledger.finish("The cat", None), rest(3, None));
        assert_eq!(ledger.finish("The dog", None), Finished::Complete);
    }

    #[test]
    fn a_marked_delta_serves_no_second_partial_match() {
        let mut ledger = cut_with(&["The"]);
        assert_eq!(
            ledger.finish("The account has five entries.", None),
            rest(3, Some(0))
        );
        assert_eq!(ledger.finish("The balance is 42.", None), rest(0, None));
    }

    #[test]
    fn a_cut_json_object_stays_whole() {
        let mut ledger = cut_with(&["{\""]);
        assert_eq!(ledger.finish("{\"x\":1}", None), rest(2, Some(0)));
        assert_eq!(ledger.finish("{\"a\":\"b\"}", None), rest(0, None));
    }

    #[test]
    fn multi_byte_text() {
        let mut ledger = cut_with(&["Grö", "ße"]);
        assert_eq!(ledger.finish("Größe 5", None), rest("Größe".len(), Some(0)));
    }

    #[test]
    fn offset_zero_stays_reachable() {
        let mut ledger = cut_with(&["-"; 70]);
        let text = format!("{}x", "-".repeat(70));
        ledger.push(&text, 0);
        assert_eq!(ledger.finish(&text, None), Finished::Complete);
    }

    #[test]
    fn a_model_message_is_complete_with_no_cut() {
        let mut ledger = DeltaLedger::new(never());
        for delta in ["See", " the", "In", " the", " log", " end"] {
            ledger.push(delta, 0);
        }
        usage(&mut ledger);
        assert_eq!(ledger.finish("See the log", None), Finished::Complete);
        usage(&mut ledger);
        assert_eq!(ledger.finish("In the end", None), Finished::Complete);
    }

    #[test]
    fn a_cut_model_message_gives_the_rest() {
        let mut ledger = cut_with(&["Wor"]);
        usage(&mut ledger);
        assert_eq!(ledger.finish("World", None), rest(3, Some(0)));
    }

    #[test]
    fn a_complete_model_message_removes_its_deltas() {
        let token = CancellationToken::new();
        let mut ledger = DeltaLedger::new(CutSignal::new(token.clone(), None));
        ledger.push("hi", 0);
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", None), Finished::Complete);
        token.cancel();
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", None), rest(0, None));
    }

    #[test]
    fn a_model_message_does_not_repeat_the_previous_one() {
        let mut ledger = DeltaLedger::new(cut());
        assert_eq!(ledger.finish("hi", Some("a")), rest(0, None));
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("b")), rest(0, None));
    }

    #[test]
    fn an_agent_update_counts_for_one_message_only() {
        let mut ledger = DeltaLedger::new(never());
        agent_updated(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("a")), rest(0, None));
        assert_eq!(ledger.finish("hi", Some("b")), Finished::Complete);
    }

    /// The text has more reachable offsets than the matching keeps.
    #[test]
    fn a_long_message_keeps_the_furthest_offsets() {
        let mut ledger = cut_with(&["a"; 100]);
        assert_eq!(ledger.finish(&"a".repeat(100), None), Finished::Complete);
    }

    #[test]
    fn a_runner_with_no_deltas_gives_the_full_text() {
        let mut ledger = DeltaLedger::new(never());
        usage(&mut ledger);
        assert!(!ledger.streamed());
        assert_eq!(ledger.finish("hi", None), rest(0, None));
    }

    #[test]
    fn an_empty_delta_is_ignored() {
        let mut ledger = DeltaLedger::new(never());
        ledger.push("", 0);
        assert!(!ledger.streamed());
        ledger.push("hi", 0);
        assert!(ledger.streamed());
    }

    #[test]
    fn usage_must_come_directly_before() {
        let mut ledger = DeltaLedger::new(never());
        ledger.push("x", 0);
        usage(&mut ledger);
        ledger.note(&AgentEvent::TurnStarted { turn: 1 });
        assert_eq!(ledger.finish("hi", None), rest(0, None));
    }

    #[test]
    fn a_graph_repeats_its_sink_once() {
        let mut ledger = DeltaLedger::new(never());
        ledger.push("hi", 0);
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("sink")), Finished::Complete);
        ledger.note(&AgentEvent::MessageOutput {
            item: paigasus_helikon_core::Item::AssistantMessage {
                content: Vec::new(),
                agent: None,
            },
        });
        assert_eq!(ledger.finish("hi", Some("graph")), Finished::Complete);
    }

    #[test]
    fn equal_texts_of_a_sequence_both_come_out() {
        let mut ledger = DeltaLedger::new(never());
        assert_eq!(ledger.finish("hi", Some("a")), rest(0, None));
        agent_updated(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("b")), rest(0, None));
    }

    #[test]
    fn equal_texts_of_one_agent_both_come_out() {
        let mut ledger = DeltaLedger::new(never());
        assert_eq!(ledger.finish("hi", Some("a")), rest(0, None));
        assert_eq!(ledger.finish("hi", Some("a")), rest(0, None));
    }

    #[test]
    fn a_named_message_repeats_an_unnamed_one() {
        let mut ledger = DeltaLedger::new(never());
        assert_eq!(ledger.finish("hi", None), rest(0, None));
        assert_eq!(ledger.finish("hi", Some("b")), Finished::Complete);
    }

    #[test]
    fn an_unnamed_message_repeats_nothing() {
        for previous in [Some("a"), None] {
            let mut ledger = DeltaLedger::new(never());
            assert_eq!(ledger.finish("hi", previous), rest(0, None));
            assert_eq!(ledger.finish("hi", None), rest(0, None), "{previous:?}");
        }
    }

    #[test]
    fn a_json_object_of_finished_texts_is_a_summary() {
        let after_two = |text: &str| {
            let mut ledger = DeltaLedger::new(never());
            ledger.finish("Hello", Some("a"));
            ledger.finish("World", Some("b"));
            ledger.finish(text, Some("par"))
        };
        assert_eq!(
            after_two("{\"a\":\"Hello\",\"b\":\"World\",\"c\":\"\"}"),
            Finished::Summary
        );
        assert_ne!(
            after_two("{\"a\":\"Hello\",\"b\":\"Other\"}"),
            Finished::Summary
        );
        assert_ne!(after_two("{\"a\":\"Hello\",\"b\":1}"), Finished::Summary);
        assert_ne!(after_two("{}"), Finished::Summary);
    }

    #[test]
    fn a_summary_can_come_after_an_agent_update() {
        let mut ledger = DeltaLedger::new(never());
        ledger.finish("Hello", Some("a"));
        agent_updated(&mut ledger);
        assert_eq!(
            ledger.finish("{\"a\":\"Hello\"}", Some("par")),
            Finished::Summary
        );
    }

    #[test]
    fn a_summary_can_come_after_an_unnamed_message() {
        let mut ledger = DeltaLedger::new(never());
        ledger.finish("Hello", None);
        assert_eq!(
            ledger.finish("{\"a\":\"Hello\"}", Some("par")),
            Finished::Summary
        );
    }

    /// The model streams an object that looks like a summary.
    #[test]
    fn a_model_message_is_no_summary() {
        let mut ledger = cut_with(&["{\"a\":"]);
        usage(&mut ledger);
        assert_eq!(ledger.finish("{\"a\":\"\"}", Some("a")), rest(5, Some(0)));
    }

    // Runs with no cut and a custom agent.

    /// A ledger with no cut that got `deltas`, all in message 0.
    fn whole_with(deltas: &[&str]) -> DeltaLedger {
        let mut ledger = DeltaLedger::new(never());
        for delta in deltas {
            ledger.push(delta, 0);
        }
        ledger
    }

    /// A wrapper agent can forward the usage and the message of an inner model with no
    /// deltas.
    #[test]
    fn a_wrapper_message_with_no_deltas_comes_out() {
        let mut ledger = whole_with(&["Draft."]);
        usage(&mut ledger);
        assert_eq!(ledger.finish("Draft.", Some("a")), Finished::Complete);
        agent_updated(&mut ledger);
        usage(&mut ledger);
        assert_eq!(ledger.finish("Safe answer.", Some("b")), rest(0, None));
    }

    #[test]
    fn an_added_footer_comes_out() {
        let mut ledger = whole_with(&["Hello"]);
        assert_eq!(
            ledger.finish("Hello. Source: x", Some("a")),
            rest(5, Some(0))
        );
    }

    #[test]
    fn a_trimmed_text_is_complete_and_leaves_no_deltas() {
        for deltas in [["Hello ", "world\n"], ["\nHello", " world"]] {
            let mut ledger = whole_with(&deltas);
            assert_eq!(ledger.finish("Hello world", Some("a")), Finished::Complete);
            agent_updated(&mut ledger);
            usage(&mut ledger);
            assert_eq!(ledger.finish("Safe answer", Some("b")), rest(0, None));
        }
    }

    #[test]
    fn a_blank_message_does_not_count_as_trimmed() {
        let mut ledger = DeltaLedger::new(never());
        assert_eq!(ledger.finish("\n", Some("a")), rest(0, None));
    }

    /// After a cut, a delta with white space can be from a sibling.
    #[test]
    fn a_trimmed_text_after_a_cut_gives_the_rest() {
        let mut ledger = cut_with(&["Hello ", "world\n"]);
        assert_eq!(ledger.finish("Hello world", Some("a")), rest(6, None));
    }

    /// A changed end does not go out after the old end.
    #[test]
    fn a_corrected_end_stays_out() {
        let mut ledger = whole_with(&["Total ", "41"]);
        assert_eq!(ledger.finish("Total 42.", Some("a")), Finished::Complete);
    }

    #[test]
    fn a_corrected_end_after_a_cut_gives_the_rest() {
        let mut ledger = cut_with(&["Total ", "41"]);
        assert_eq!(ledger.finish("Total 42.", Some("a")), rest(6, None));
    }

    #[test]
    fn a_streamed_object_with_an_empty_text_is_no_summary() {
        let mut ledger = whole_with(&["{\"error\":", "\"\"}"]);
        assert_eq!(
            ledger.finish("{\"error\":\"\"}", Some("a")),
            Finished::Complete
        );
    }

    /// The delta of a sibling at the end hides the text from the trim rule.
    #[test]
    fn a_streamed_object_with_a_finished_text_is_no_summary() {
        for sibling in [&[][..], &["x"][..]] {
            let mut ledger = whole_with(&["ok"]);
            usage(&mut ledger);
            assert_eq!(ledger.finish("ok", Some("a")), Finished::Complete);
            agent_updated(&mut ledger);
            for delta in ["{\"status\":", "\"ok\"}"].iter().chain(sibling) {
                ledger.push(delta, 0);
            }
            assert_eq!(
                ledger.finish("{\"status\":\"ok\"}", Some("b")),
                Finished::Complete,
                "{sibling:?}"
            );
        }
    }

    /// The short message of a wrapper agent must not take the deltas of its
    /// sibling. The end of the short message stays missing.
    #[test]
    fn a_wrapper_message_leaves_the_deltas_of_a_sibling() {
        let mut ledger = whole_with(&["See", " the log"]);
        usage(&mut ledger);
        assert_eq!(ledger.finish("See x", Some("w")), Finished::Complete);
        assert_eq!(ledger.unclaimed(), "See the log".len());
        usage(&mut ledger);
        assert_eq!(ledger.finish("See the log", Some("a")), Finished::Complete);
    }

    #[test]
    fn a_silent_custom_message_leaves_the_deltas_of_a_sibling() {
        let mut ledger = whole_with(&["See", " the log"]);
        assert_eq!(ledger.finish("See x", Some("w")), Finished::Complete);
        usage(&mut ledger);
        assert_eq!(ledger.finish("See the log", Some("a")), Finished::Complete);
    }

    /// A parallel agent has a graph with one sink and a model branch with an equal
    /// text. The repeat of the graph must not take the deltas of the model branch.
    #[test]
    fn a_graph_repeat_leaves_the_deltas_of_a_sibling() {
        let mut ledger = whole_with(&["hi", "hi"]);
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("sink")), Finished::Complete);
        output(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("graph")), Finished::Complete);
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("b")), Finished::Complete);
    }

    /// A ledger that got a finished model message `hi`, then an empty model response.
    /// The response gives a `ModelUsage` and no message.
    fn after_an_empty_response(cut: CutSignal) -> DeltaLedger {
        let mut ledger = DeltaLedger::new(cut);
        ledger.push("hi", 0);
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("a")), Finished::Complete);
        output(&mut ledger);
        ledger.note(&AgentEvent::TurnStarted { turn: 2 });
        usage(&mut ledger);
        ledger
    }

    #[test]
    fn a_workflow_answer_after_an_empty_response_comes_once() {
        let mut ledger = after_an_empty_response(never());
        assert_eq!(ledger.finish("hi", Some("graph")), Finished::Complete);
    }

    /// In a graph with a sequence, the last child can have an empty response. Other
    /// messages and an `AgentUpdated` can come between the answer and its repeat.
    #[test]
    fn a_workflow_answer_can_repeat_an_older_text() {
        let mut ledger = after_an_empty_response(never());
        ledger.push("saved", 0);
        assert_eq!(ledger.finish("saved", Some("b")), Finished::Complete);
        agent_updated(&mut ledger);
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("graph")), Finished::Complete);
    }

    #[test]
    fn a_summary_after_an_empty_response_is_a_summary() {
        let mut ledger = after_an_empty_response(never());
        assert_eq!(
            ledger.finish("{\"a\":\"hi\"}", Some("par")),
            Finished::Summary
        );
    }

    #[test]
    fn a_new_text_after_an_empty_response_comes_out() {
        for text in ["bye", "{\"a\":\"bye\"}"] {
            let mut ledger = after_an_empty_response(never());
            assert_eq!(ledger.finish(text, Some("w")), rest(0, None));
        }
    }

    /// After a cut, a finished model message can have an equal text and no deltas.
    #[test]
    fn a_cut_run_does_not_look_for_a_repeat_after_a_usage() {
        for text in ["hi", "{\"a\":\"hi\"}"] {
            let token = CancellationToken::new();
            let mut ledger = after_an_empty_response(CutSignal::new(token.clone(), None));
            token.cancel();
            assert_eq!(ledger.finish(text, Some("b")), rest(0, None));
        }
    }

    /// With no deltas in the run, two equal model messages both come out.
    #[test]
    fn equal_model_texts_of_a_runner_with_no_deltas_both_come_out() {
        let mut ledger = DeltaLedger::new(never());
        for agent in ["a", "b"] {
            usage(&mut ledger);
            assert_eq!(ledger.finish("hi", Some(agent)), rest(0, None));
        }
    }

    /// The message `a ,` takes the first delta of the other model message. So a match
    /// of length 0 does not prove that a model message has no deltas.
    #[test]
    fn a_model_message_is_complete_with_no_match() {
        let mut ledger = whole_with(&["a ,", "a", " in , a", " ", ",", " in"]);
        usage(&mut ledger);
        assert_eq!(ledger.finish("a ,", None), Finished::Complete);
        assert_eq!(ledger.match_deltas("a in , a , in").0, 0);
        usage(&mut ledger);
        assert_eq!(ledger.finish("a in , a , in", None), Finished::Complete);
    }

    /// The documented limit: old deltas that no message claimed hide
    /// that the message of a wrapper agent has no deltas.
    #[test]
    fn old_deltas_hide_a_wrapper_message() {
        let mut ledger = whole_with(&["Checking the balance..."]);
        agent_updated(&mut ledger);
        usage(&mut ledger);
        assert_eq!(ledger.finish("Safe answer.", Some("b")), Finished::Complete);

        let mut ledger = whole_with(&["A long draft answer"]);
        assert_eq!(ledger.finish("Final.", Some("a")), rest(0, None));
        agent_updated(&mut ledger);
        usage(&mut ledger);
        assert_eq!(ledger.finish("Safe answer.", Some("b")), Finished::Complete);
    }

    /// The documented limit: the names do not show that the graph repeats its sink.
    #[test]
    fn a_graph_with_the_name_of_its_sink_repeats() {
        let mut ledger = whole_with(&["hi"]);
        usage(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("bot")), Finished::Complete);
        output(&mut ledger);
        assert_eq!(ledger.finish("hi", Some("bot")), rest(0, None));
    }

    #[test]
    fn appended_text_makes_a_message_mixed() {
        let mut ledger = DeltaLedger::new(cut());
        ledger.push("Wor", 1);
        ledger.appended(1, 2);
        assert_eq!(ledger.finish("World", None), rest(3, None));
    }

    /// The documented limit: after a cut, the matching uses text only.
    #[test]
    fn an_equal_sibling_delta_counts_as_sent() {
        let mut ledger = cut_with(&["See", " in", " the"]);
        assert_eq!(ledger.finish("See in the log", None), rest(10, Some(0)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_fired_token_means_cut() {
        let token = CancellationToken::new();
        let signal = CutSignal::new(token.clone(), None);
        assert!(!signal.may_be_cut());
        assert!(!DeltaLedger::new(signal.clone()).may_be_cut());
        token.cancel();
        assert!(signal.may_be_cut());
        assert!(DeltaLedger::new(signal).may_be_cut());
    }

    #[tokio::test(start_paused = true)]
    async fn a_passed_deadline_means_cut() {
        let timeout = Duration::from_secs(30);
        let signal = CutSignal::new(CancellationToken::new(), Some(timeout));
        tokio::time::advance(timeout - Duration::from_millis(1)).await;
        assert!(!signal.may_be_cut());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(signal.may_be_cut());
    }

    #[tokio::test(start_paused = true)]
    async fn a_very_large_timeout_gives_no_deadline() {
        let signal = CutSignal::new(CancellationToken::new(), Some(Duration::MAX));
        assert!(!signal.may_be_cut());
    }

    #[tokio::test(start_paused = true)]
    async fn never_is_not_cut() {
        tokio::time::advance(Duration::from_secs(3600)).await;
        assert!(!CutSignal::never().may_be_cut());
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

    /// Merge the streams in a random order. `finish` gets the index of each stream at a
    /// random point after its last delta.
    fn random_merge(
        rng: &mut Lcg,
        ledger: &mut DeltaLedger,
        mut streams: Vec<VecDeque<&str>>,
        mut finish: impl FnMut(&mut DeltaLedger, usize),
    ) {
        let mut open: Vec<usize> = (0..streams.len()).collect();
        while !open.is_empty() {
            let pick = rng.below(open.len());
            let i = open[pick];
            if let Some(chunk) = streams[i].pop_front() {
                ledger.push(chunk, 0);
                continue;
            }
            open.swap_remove(pick);
            finish(ledger, i);
        }
    }

    #[test]
    fn random_streams_with_no_cut_are_complete() {
        const WORDS: [&str; 6] = ["the", "a", "an", ",", "log", "in"];
        let mut rng = Lcg(1131);
        for _ in 0..2000 {
            let texts: Vec<String> = (0..2 + rng.below(3))
                .map(|_| {
                    (0..1 + rng.below(12))
                        .map(|_| WORDS[rng.below(WORDS.len())])
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            let streams = texts
                .iter()
                .map(|text| random_chunks(&mut rng, text))
                .collect();
            let mut ledger = DeltaLedger::new(never());
            random_merge(&mut rng, &mut ledger, streams, |ledger, i| {
                usage(ledger);
                assert!(ledger.unclaimed() >= texts[i].len(), "texts: {texts:?}");
                let finished = ledger.finish(&texts[i], None);
                assert_eq!(finished, Finished::Complete, "texts: {texts:?}");
            });
        }
    }

    /// Model responses with no message come at random points. At the end, workflow
    /// agents repeat the texts, directly after such a response.
    #[test]
    fn random_streams_with_empty_responses_repeat_nothing() {
        const WORDS: [&str; 6] = ["the", "a", "an", ",", "log", "in"];
        let mut rng = Lcg(1131);
        let mut empty = Lcg(7);
        for _ in 0..2000 {
            let texts: Vec<String> = (0..2 + rng.below(3))
                .map(|_| {
                    (0..1 + rng.below(12))
                        .map(|_| WORDS[rng.below(WORDS.len())])
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect();
            let streams = texts
                .iter()
                .map(|text| random_chunks(&mut rng, text))
                .collect();
            let mut ledger = DeltaLedger::new(never());
            random_merge(&mut rng, &mut ledger, streams, |ledger, i| {
                if empty.below(2) == 0 {
                    usage(ledger);
                    ledger.note(&AgentEvent::TurnStarted { turn: 2 });
                }
                usage(ledger);
                let finished = ledger.finish(&texts[i], Some("model"));
                assert_eq!(finished, Finished::Complete, "texts: {texts:?}");
                output(ledger);
            });
            let summary = serde_json::to_string(&BTreeMap::from_iter(texts.iter().enumerate()));
            for text in texts.iter().chain([&summary.unwrap()]) {
                usage(&mut ledger);
                let finished = ledger.finish(text, Some("workflow"));
                assert!(
                    !matches!(finished, Finished::Rest { .. }),
                    "{finished:?} for {text:?}, texts: {texts:?}"
                );
                output(&mut ledger);
            }
        }
    }

    /// Each stream has its own characters, so a sibling delta cannot match. The result
    /// of each message is then exact, also after a cut.
    #[test]
    fn random_streams_with_a_cut_give_the_exact_rest() {
        const ALPHABETS: [[char; 3]; 4] = [
            ['a', 'b', 'ä'],
            ['c', 'd', 'é'],
            ['e', 'f', '€'],
            ['g', 'h', '𝄞'],
        ];
        let mut rng = Lcg(1131);
        for _ in 0..2000 {
            let texts: Vec<String> = ALPHABETS[..2 + rng.below(3)]
                .iter()
                .map(|alphabet| {
                    (0..1 + rng.below(30))
                        .map(|_| alphabet[rng.below(alphabet.len())])
                        .collect()
                })
                .collect();
            let mut dropped = Vec::new();
            let mut kept_len = Vec::new();
            let streams: Vec<_> = texts
                .iter()
                .map(|text| {
                    let mut chunks = random_chunks(&mut rng, text);
                    let drop = rng.below(chunks.len() + 1);
                    chunks.truncate(chunks.len() - drop);
                    dropped.push(drop);
                    kept_len.push(chunks.iter().map(|chunk| chunk.len()).sum::<usize>());
                    chunks
                })
                .collect();
            let mut ledger = DeltaLedger::new(cut());
            random_merge(&mut rng, &mut ledger, streams, |ledger, i| {
                let finished = ledger.finish(&texts[i], None);
                if dropped[i] == 0 {
                    assert_eq!(finished, Finished::Complete, "texts: {texts:?}");
                } else {
                    assert!(
                        matches!(finished, Finished::Rest { from, .. } if from == kept_len[i]),
                        "{finished:?}, kept {}, texts: {texts:?}",
                        kept_len[i]
                    );
                }
            });
        }
    }
}
