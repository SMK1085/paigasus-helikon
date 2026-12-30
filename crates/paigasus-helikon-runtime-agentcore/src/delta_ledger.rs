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
//! - A custom agent that sends no `ModelUsage` and changes its text after it streamed
//!   gets the full message after the deltas.
//! - Two custom branches of a `ParallelAgent` can send equal texts with no
//!   `ModelUsage`, one directly after the other. The second text does not go out.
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
    /// message of a model. Workflow agents and custom agents do not.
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
        // With no cut, the text of a model message is the join of its deltas. The
        // `streamed` condition is for a runner that yields no deltas.
        let finished = if self.after_usage && self.streamed && !self.may_be_cut() {
            let (_, path) = self.match_deltas(text);
            self.remove(&path);
            Finished::Complete
        } else if let Some(repeat) = self.repeat_of_finished(text, agent) {
            repeat
        } else {
            self.claim(text)
        };
        self.agent_updated = false;
        self.previous = Some(Message {
            text: text.to_owned(),
            agent: agent.map(str::to_owned),
        });
        self.finished.insert(text.to_owned());
        finished
    }

    /// Call this after each event of the run, also after a `MessageOutput`.
    pub(crate) fn note(&mut self, ev: &AgentEvent) {
        self.after_usage = matches!(ev, AgentEvent::ModelUsage { .. });
        self.agent_updated |= matches!(ev, AgentEvent::AgentUpdated { .. });
    }

    /// The answer for a message with which a workflow agent repeats earlier messages.
    /// Such a message does not come from a model, names a different agent than the
    /// previous message, and comes with no `AgentUpdated` between them. A sequence
    /// sends `AgentUpdated`, so equal texts of its agents both go out.
    fn repeat_of_finished(&self, text: &str, agent: Option<&str>) -> Option<Finished> {
        if self.after_usage || self.agent_updated {
            return None;
        }
        let previous = self.previous.as_ref()?;
        if previous.agent.as_deref()? == agent? {
            return None;
        }
        if previous.text == text {
            // A `GraphAgent` with one sink.
            return Some(Finished::Complete);
        }
        let object: Map<String, Value> = serde_json::from_str(text).ok()?;
        let repeats = !object.is_empty()
            && object.values().all(|value| {
                value
                    .as_str()
                    .is_some_and(|value| value.is_empty() || self.finished.contains(value))
            });
        repeats.then_some(Finished::Summary)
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
    fn equal_texts_with_an_unnamed_agent_both_come_out() {
        let mut ledger = DeltaLedger::new(never());
        assert_eq!(ledger.finish("hi", None), rest(0, None));
        assert_eq!(ledger.finish("hi", Some("b")), rest(0, None));
        assert_eq!(ledger.finish("hi", None), rest(0, None));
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
                let finished = ledger.finish(&texts[i], None);
                assert_eq!(finished, Finished::Complete, "texts: {texts:?}");
            });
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
