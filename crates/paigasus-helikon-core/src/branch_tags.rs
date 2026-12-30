//! The source of the events of a merged stream. A marker event,
//! [`AgentEvent::BranchChanged`], names the path of the events that follow it.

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
}
