//! The source of the events of a merged stream. A marker event,
//! [`AgentEvent::BranchChanged`], names the path of the events that follow it.

use tokio_util::sync::CancellationToken;

use crate::workflow::may_yield;
use crate::AgentEvent;

/// Folds an event stream into the path of its current source.
///
/// A stream starts at the empty path. Each [`AgentEvent::BranchChanged`]
/// changes the path for the events that follow it. Use a new tracker for each
/// run, because a cut stream can end at the path of a branch.
#[derive(Debug, Clone, Default)]
pub struct BranchTracker {
    path: Vec<String>,
}

impl BranchTracker {
    /// Make a tracker at the empty path.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Call this for each event, in order. `true` if the event is a marker.
    pub fn observe(&mut self, event: &AgentEvent) -> bool {
        let AgentEvent::BranchChanged { path } = event else {
            return false;
        };
        self.path.clone_from(path);
        true
    }

    /// The path of the last observed event.
    #[must_use]
    pub fn path(&self) -> &[String] {
        &self.path
    }
}

/// The markers of one run of an agent that merges the streams of its branches.
///
/// The markers are lazy: one comes only directly before an event whose path
/// differs from the path that the consumer has.
#[derive(Debug)]
pub(crate) struct BranchTags {
    /// The path element of each branch.
    keys: Vec<String>,
    /// The path in the stream of each branch.
    inner: Vec<BranchTracker>,
    /// The path that the consumer has now.
    sent: Vec<String>,
}

impl BranchTags {
    /// Make the state for a run with one branch for each key.
    pub(crate) fn new(keys: Vec<String>) -> Self {
        Self {
            inner: vec![BranchTracker::new(); keys.len()],
            keys,
            sent: Vec::new(),
        }
    }

    /// The events to yield for `event` of branch `i`: a marker if the path changes,
    /// then the event. A marker of the branch and a delta after a cancel give nothing.
    /// Call this in yield order, not in arrival order.
    ///
    /// The caller must check [`may_yield`] again directly before each `yield`. The
    /// consumer can fire the token while it gets the marker, and no delta comes after
    /// a cancel. A marker always passes that check, so the recorded path is correct.
    pub(crate) fn tag(
        &mut self,
        i: usize,
        event: AgentEvent,
        cancel: &CancellationToken,
    ) -> impl Iterator<Item = AgentEvent> {
        // Without this check, a marker goes out for a delta that is then skipped.
        let event = self.take(i, event).filter(|ev| may_yield(cancel, ev));
        let marker = event.as_ref().and_then(|_| self.mark(Some(i)));
        marker.into_iter().chain(event)
    }

    /// Keep a marker of branch `i` and give nothing. Give each other event
    /// back.
    fn take(&mut self, i: usize, event: AgentEvent) -> Option<AgentEvent> {
        (!self.inner[i].observe(&event)).then_some(event)
    }

    /// The marker to yield before an event of `source`. `None` is the agent
    /// itself. The caller must yield the marker, because this function records
    /// that the consumer has it.
    pub(crate) fn mark(&mut self, source: Option<usize>) -> Option<AgentEvent> {
        // This runs for each delta, so it compares before it allocates.
        let same = match source {
            None => self.sent.is_empty(),
            Some(i) => self
                .sent
                .split_first()
                .is_some_and(|(key, rest)| *key == self.keys[i] && rest == self.inner[i].path()),
        };
        if same {
            return None;
        }
        self.sent.clear();
        if let Some(i) = source {
            self.sent.push(self.keys[i].clone());
            self.sent.extend_from_slice(self.inner[i].path());
        }
        Some(AgentEvent::BranchChanged {
            path: self.sent.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(text: &str) -> AgentEvent {
        AgentEvent::TokenDelta {
            text: text.to_owned(),
        }
    }

    fn marker(path: &[&str]) -> AgentEvent {
        AgentEvent::BranchChanged {
            path: path.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn a_tracker_starts_at_the_empty_path_and_follows_the_markers() {
        let mut tracker = BranchTracker::new();
        assert!(!tracker.observe(&delta("x")));
        assert!(tracker.path().is_empty());
        assert!(tracker.observe(&marker(&["a", "b"])));
        assert!(!tracker.observe(&delta("y")));
        assert_eq!(tracker.path(), ["a", "b"]);
        assert!(tracker.observe(&marker(&[])));
        assert!(tracker.path().is_empty());
    }

    fn tags() -> BranchTags {
        BranchTags::new(vec!["a".to_owned(), "b".to_owned()])
    }

    /// The path of the marker, if there is one.
    fn path_of(marker: Option<AgentEvent>) -> Option<Vec<String>> {
        marker.map(|ev| match ev {
            AgentEvent::BranchChanged { path } => path,
            other => panic!("not a marker: {other:?}"),
        })
    }

    fn path(elements: &[&str]) -> Option<Vec<String>> {
        Some(elements.iter().map(|s| (*s).to_owned()).collect())
    }

    #[test]
    fn a_marker_comes_only_when_the_path_changes() {
        let mut tags = tags();
        assert!(matches!(
            tags.take(0, delta("x")),
            Some(AgentEvent::TokenDelta { text }) if text == "x"
        ));
        assert_eq!(path_of(tags.mark(Some(0))), path(&["a"]));
        assert_eq!(path_of(tags.mark(Some(0))), None);
        assert_eq!(path_of(tags.mark(Some(1))), path(&["b"]));
        assert_eq!(path_of(tags.mark(Some(0))), path(&["a"]));
    }

    #[test]
    fn a_skipped_delta_gives_no_marker_and_records_none() {
        let mut tags = tags();
        let cancel = CancellationToken::new();
        assert_eq!(tags.tag(0, delta("x"), &cancel).count(), 2);
        cancel.cancel();
        assert_eq!(tags.tag(1, delta("y"), &cancel).count(), 0);
        let done = AgentEvent::TurnStarted { turn: 1 };
        let events: Vec<_> = tags.tag(1, done, &cancel).collect();
        assert!(matches!(
            &events[..],
            [AgentEvent::BranchChanged { path }, AgentEvent::TurnStarted { .. }] if path == &["b"]
        ));
    }

    #[test]
    fn a_nested_marker_gives_the_joined_path() {
        let mut tags = tags();
        assert!(tags.take(0, marker(&["x"])).is_none());
        assert_eq!(path_of(tags.mark(Some(0))), path(&["a", "x"]));
        // The inner path of one branch does not change another branch.
        assert_eq!(path_of(tags.mark(Some(1))), path(&["b"]));
        assert_eq!(path_of(tags.mark(Some(0))), path(&["a", "x"]));
        assert!(tags.take(0, marker(&["x", "y"])).is_none());
        assert_eq!(path_of(tags.mark(Some(0))), path(&["a", "x", "y"]));
        assert!(tags.take(0, marker(&[])).is_none());
        assert_eq!(path_of(tags.mark(Some(0))), path(&["a"]));
    }

    #[test]
    fn the_agent_itself_has_the_empty_path() {
        let mut tags = tags();
        assert_eq!(path_of(tags.mark(None)), None, "a stream starts there");
        assert_eq!(path_of(tags.mark(Some(1))), path(&["b"]));
        assert_eq!(path_of(tags.mark(None)), path(&[]));
        assert_eq!(path_of(tags.mark(None)), None);
    }
}
