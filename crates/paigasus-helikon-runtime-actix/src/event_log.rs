//! Bounded append-only event log with `Notify`-based replay and live subscription.
//!
//! [`EventLog`] is the backbone shared by every HTTP transport (one-shot, SSE, WebSocket).
//! Events are stored in a bounded ring (via [`VecDeque`](std::collections::VecDeque)); once the
//! ring is full the oldest events are evicted from the head. Subscribers receive a seamless
//! replay-then-live stream that ends automatically when a terminal event is yielded.
//! A branch marker that eviction removed comes back for a reader that has a gap.

use futures_util::Stream;
use paigasus_helikon_core::{AgentEvent, BranchTracker};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use tokio::sync::Notify;

/// Mutable state inside [`EventLog`], protected by a [`Mutex`].
struct EventLogInner {
    /// Retained events. May be shorter than total appended events due to ring eviction.
    events: VecDeque<AgentEvent>,
    /// Sequence number of the first retained event. Increases monotonically as events are evicted.
    first_seq: u64,
    /// The path after the last evicted event. It applies to the first retained event if that
    /// event is not a marker.
    removed_path: BranchTracker,
    /// Set to `true` once a branch marker was evicted.
    marker_removed: bool,
    /// Set to `true` once a terminal event has been appended or [`EventLog::mark_terminal`] is called.
    terminal: bool,
}

/// Bounded append-only event log with `Notify`-based wakeups.
///
/// Wrapped in an [`Arc`] and shared across all subscribers and transport handlers.
/// Appends to a bounded ring; once the ring is full the oldest event is evicted and
/// `first_seq` is incremented. Each append wakes all live subscribers via
/// [`tokio::sync::Notify`].
pub(crate) struct EventLog {
    inner: Mutex<EventLogInner>,
    notify: Notify,
    max_events: usize,
}

/// Snapshot slice returned by [`EventLog::read_from`].
pub(crate) struct ReadSlice {
    /// Sequence number of the first retained event in the log.
    ///
    /// If the requested cursor was evicted by ring truncation, this will be greater than
    /// the cursor the caller passed; the returned events start at `first_seq`.
    // Exposes the eviction-gap boundary for callers that detect truncation; the
    // batch-drain `subscribe` path relies on `read_from`'s already-clamped
    // `next_cursor` and does not read this field directly.
    #[allow(dead_code)]
    pub first_seq: u64,
    /// Events from `max(cursor, first_seq)` up to the current tail (exclusive).
    ///
    /// For a cursor before `first_seq`, a restored branch marker can come first. It has no
    /// sequence number of its own, so `next_cursor` does not count it.
    pub events: Vec<AgentEvent>,
    /// The sequence number the caller should pass on the next [`EventLog::read_from`] call.
    ///
    /// The replay-then-tail [`EventLog::subscribe`] path advances its cursor to this
    /// value after each batch read.
    pub next_cursor: u64,
    /// `true` once the run has ended (a terminal event was appended or `mark_terminal` called).
    pub terminal: bool,
}

/// Unfold state for [`EventLog::subscribe`]: the resume cursor, a once-cloned
/// batch buffer drained in order, and the terminal flag.
struct SubscribeState {
    cursor: u64,
    pending: std::vec::IntoIter<AgentEvent>,
    done: bool,
}

impl EventLog {
    /// Create a new log that retains at most `max_events` events.
    ///
    /// When the log is full, the oldest event is evicted before each new append.
    ///
    /// # Panics
    ///
    /// Panics if `max_events` is zero: a zero-capacity ring would evict every
    /// event — including the terminal one — leaving subscribers waiting forever.
    pub fn new(max_events: usize) -> Self {
        assert!(max_events > 0, "max_events must be > 0");
        Self {
            inner: Mutex::new(EventLogInner {
                events: VecDeque::with_capacity(max_events.min(64)),
                first_seq: 0,
                removed_path: BranchTracker::new(),
                marker_removed: false,
                terminal: false,
            }),
            notify: Notify::new(),
            max_events,
        }
    }

    /// Append an event to the log.
    ///
    /// If the ring is full, the oldest event is evicted and `first_seq` is incremented.
    /// Automatically sets the terminal flag when `ev` is `RunCompleted` or `RunFailed`.
    /// Always wakes all live subscribers via [`Notify::notify_waiters`] after appending.
    pub fn append(&self, ev: AgentEvent) {
        let terminal = ev.is_terminal();
        let mut inner = self.inner.lock().expect("EventLog mutex poisoned");
        inner.events.push_back(ev);
        while inner.events.len() > self.max_events {
            if let Some(removed) = inner.events.pop_front() {
                let is_marker = inner.removed_path.observe(&removed);
                inner.marker_removed |= is_marker;
            }
            inner.first_seq += 1;
        }
        if terminal {
            inner.terminal = true;
        }
        drop(inner);
        self.notify.notify_waiters();
    }

    /// Mark the log as terminal without appending an event.
    ///
    /// Used by the start-error path when no run events were ever emitted.
    /// Wakes all live subscribers so they can observe the terminal state and finish.
    pub fn mark_terminal(&self) {
        let mut inner = self.inner.lock().expect("EventLog mutex poisoned");
        inner.terminal = true;
        drop(inner);
        self.notify.notify_waiters();
    }

    /// Return a slice of retained events starting at `cursor`.
    ///
    /// If `cursor` is less than `first_seq` (the cursor was evicted by ring truncation),
    /// the slice starts at `first_seq` instead. Callers can detect this via `slice.first_seq`.
    /// If eviction removed a branch marker and the first retained event is not one, the slice
    /// then starts with a marker for the path of that event. Without it, the reader would give
    /// the retained events to the wrong branch.
    pub fn read_from(&self, cursor: u64) -> ReadSlice {
        let inner = self.inner.lock().expect("EventLog mutex poisoned");
        let first_seq = inner.first_seq;
        let terminal = inner.terminal;

        // Clamp cursor up to first_seq: an under-range cursor starts at the earliest retained event.
        let effective_cursor = cursor.max(first_seq);
        // How many events to skip from the front of the deque.
        let skip = (effective_cursor - first_seq) as usize;
        let mut events: Vec<AgentEvent> = inner.events.iter().skip(skip).cloned().collect();
        let next_cursor = effective_cursor + events.len() as u64;
        if cursor < first_seq
            && inner.marker_removed
            && !matches!(events.first(), Some(AgentEvent::BranchChanged { .. }))
        {
            let path = inner.removed_path.path().to_vec();
            events.insert(0, AgentEvent::BranchChanged { path });
        }

        ReadSlice {
            first_seq,
            events,
            next_cursor,
            terminal,
        }
    }

    /// Subscribe to this log, returning a stream of events.
    ///
    /// The stream first replays all retained events from `from` (clamped to `first_seq` if
    /// evicted), then delivers new events in real time. The stream ends after the first terminal
    /// event is yielded; if the log is already terminal at subscription time, only the retained
    /// events are delivered before the stream closes.
    ///
    /// The returned stream is `Unpin` (wrapped in `Pin<Box<…>>`) so callers can drive it with
    /// `stream.next().await` without additional pinning.
    ///
    /// # Lost-wakeup avoidance
    ///
    /// Each iteration creates a [`Notify::notified`] future, pins it on the stack, and calls
    /// [`.enable()`] *before* calling `read_from`. This guarantees that any
    /// [`Notify::notify_waiters`] fired between `read_from` returning an empty slice and the
    /// subsequent `.await` is not lost: merely constructing `notified()` without `enable()` does
    /// **not** register the waiter.
    ///
    /// # Pinning rationale
    ///
    /// The async block is `!Unpin` because its state machine stores a `Notified<'_>` value that
    /// borrows `log.notify` (which is also in the state), creating an apparent self-reference.
    /// Wrapping the `Unfold` stream in [`Box::pin`] pins the state machine on the heap, making
    /// the returned `Pin<Box<…>>` `Unpin` — callers need not pin it themselves.
    ///
    /// [`Notify::notified`]: tokio::sync::Notify::notified
    /// [`.enable()`]: tokio::sync::futures::Notified::enable
    pub fn subscribe(self: &Arc<Self>, from: u64) -> impl Stream<Item = AgentEvent> + Send + Unpin {
        let log = Arc::clone(self);

        // Each `read_from` clones the available tail ONCE into `pending`; we drain
        // `pending` one event at a time without re-reading, so replaying N retained
        // events is O(n), not O(n²). The notify-before-read ordering is preserved:
        // the wakeup future is still registered (and `enable()`d) before each read
        // that may need to wait.
        Box::pin(futures_util::stream::unfold(
            SubscribeState {
                cursor: from,
                pending: Vec::new().into_iter(),
                done: false,
            },
            move |mut state| {
                let log = Arc::clone(&log);
                async move {
                    if state.done {
                        return None;
                    }
                    // Fast path: drain the previously-read batch first.
                    if let Some(ev) = state.pending.next() {
                        state.done = ev.is_terminal();
                        return Some((ev, state));
                    }
                    loop {
                        // Register the wakeup BEFORE reading (lost-wakeup avoidance).
                        let notif = log.notify.notified();
                        tokio::pin!(notif);
                        notif.as_mut().enable();

                        let slice = log.read_from(state.cursor);
                        if !slice.events.is_empty() {
                            // Advance past the whole batch (and past any eviction gap:
                            // `read_from` clamps `next_cursor` up from `first_seq`).
                            state.cursor = slice.next_cursor;
                            state.pending = slice.events.into_iter();
                            let ev = state.pending.next().expect("slice.events non-empty");
                            state.done = ev.is_terminal();
                            return Some((ev, state));
                        }
                        if slice.terminal {
                            // No retained events at/after the cursor and the run ended
                            // (mark_terminal with no events, or everything evicted).
                            return None;
                        }
                        notif.await;
                    }
                }
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use paigasus_helikon_core::{AgentEvent, TokenUsage};
    use std::sync::Arc;

    fn delta(s: &str) -> AgentEvent {
        AgentEvent::TokenDelta { text: s.into() }
    }
    fn marker(path: &[&str]) -> AgentEvent {
        AgentEvent::BranchChanged {
            path: path.iter().map(|p| (*p).to_owned()).collect(),
        }
    }
    fn done() -> AgentEvent {
        AgentEvent::RunCompleted {
            usage: TokenUsage::default(),
        }
    }

    #[test]
    #[should_panic(expected = "max_events must be > 0")]
    fn new_rejects_zero_capacity() {
        let _ = EventLog::new(0);
    }

    #[test]
    fn read_from_cursor_returns_tail_and_terminal() {
        let log = EventLog::new(1024);
        log.append(delta("a"));
        log.append(delta("b"));
        log.append(done());
        let slice = log.read_from(0);
        assert_eq!(slice.events.len(), 3);
        assert!(slice.terminal);
        assert_eq!(log.read_from(slice.next_cursor).events.len(), 0);
    }

    #[test]
    fn bounded_ring_truncates_head() {
        let log = EventLog::new(2);
        log.append(delta("a"));
        log.append(delta("b"));
        log.append(delta("c"));
        let slice = log.read_from(0);
        assert_eq!(slice.first_seq, 1); // "a" evicted
        assert_eq!(slice.events.len(), 2);
    }

    #[tokio::test]
    async fn subscribe_replays_then_tails_until_terminal() {
        let log = Arc::new(EventLog::new(1024));
        log.append(delta("a"));
        let mut sub = log.subscribe(0);
        let l2 = log.clone();
        tokio::spawn(async move {
            l2.append(delta("b"));
            l2.append(done());
        });
        let mut got = Vec::new();
        while let Some(ev) = sub.next().await {
            got.push(ev);
        }
        assert_eq!(got.len(), 3); // a (replay) + b + done, then stream ends
    }

    /// Verify that `subscribe` skips the eviction gap in one step when the ring advances past the
    /// subscriber's cursor.
    ///
    /// Without the `cursor.max(first_seq)` fix the subscriber would repeatedly re-read and
    /// re-emit the first retained event (`c`) until its internal cursor walked up from 0 to
    /// `first_seq`, producing duplicate emissions.
    #[tokio::test]
    async fn subscribe_skips_gap_on_ring_eviction() {
        let log = Arc::new(EventLog::new(2));
        log.append(delta("a"));
        log.append(delta("b"));
        log.append(delta("c")); // ring now [b, c], first_seq = 1
        let sub = log.subscribe(0); // under-range cursor
        log.append(done()); // ring now [c, done], first_seq = 2
        let got: Vec<_> = sub.collect().await;
        // c (first retained) + done — each exactly once, no duplicates
        assert_eq!(got.len(), 2);
    }

    /// Verify that a fast append between subscribe creation and first poll is NOT lost.
    ///
    /// This proves the notify-before-read ordering: because `enable()` is called before
    /// `read_from`, a `notify_waiters()` fired between the two cannot be missed.
    #[tokio::test]
    async fn subscribe_does_not_lose_fast_appended_event() {
        let log = Arc::new(EventLog::new(1024));
        // Subscribe before any events.
        let mut sub = log.subscribe(0);
        // Append immediately — before the stream is first polled.
        log.append(delta("x"));
        log.append(done());
        let mut got = Vec::new();
        while let Some(ev) = sub.next().await {
            got.push(ev);
        }
        assert_eq!(got.len(), 2);
    }

    /// A large replay must drain in one batch, in order, with no duplicates or
    /// drops — guards the O(n) batch-drain rewrite of `subscribe`.
    #[tokio::test]
    async fn subscribe_replays_large_log_in_order() {
        let log = Arc::new(EventLog::new(8192));
        for i in 0..5000u32 {
            log.append(delta(&i.to_string()));
        }
        log.append(done());
        let got: Vec<_> = log.subscribe(0).collect().await;
        assert_eq!(got.len(), 5001);
        assert!(matches!(&got[0], AgentEvent::TokenDelta { text } if text == "0"));
        assert!(matches!(&got[4999], AgentEvent::TokenDelta { text } if text == "4999"));
        assert!(matches!(&got[5000], AgentEvent::RunCompleted { .. }));
    }

    #[test]
    fn a_removed_marker_comes_back_in_front() {
        let log = EventLog::new(2);
        log.append(marker(&["a"]));
        log.append(delta("1"));
        log.append(delta("2")); // removes the marker
        let slice = log.read_from(0);
        assert_eq!(slice.events.len(), 3);
        assert!(matches!(&slice.events[0], AgentEvent::BranchChanged { path } if path == &["a"]));
        assert_eq!(slice.next_cursor, 3); // the restored marker does not count
    }

    #[test]
    fn no_marker_is_added_without_markers() {
        let log = EventLog::new(2);
        log.append(delta("1"));
        log.append(delta("2"));
        log.append(delta("3"));
        let slice = log.read_from(0);
        assert_eq!(slice.events.len(), 2);
        assert!(matches!(&slice.events[0], AgentEvent::TokenDelta { text } if text == "2"));
    }

    #[test]
    fn no_marker_is_added_before_a_kept_marker() {
        let log = EventLog::new(2);
        log.append(marker(&["a"]));
        log.append(marker(&["b"]));
        log.append(delta("1")); // removes the marker of "a"
        let slice = log.read_from(0);
        assert_eq!(slice.events.len(), 2);
        assert!(matches!(&slice.events[0], AgentEvent::BranchChanged { path } if path == &["b"]));
    }

    #[test]
    fn no_marker_is_added_with_no_gap() {
        let log = EventLog::new(2);
        log.append(marker(&["a"]));
        log.append(delta("1"));
        log.append(delta("2"));
        let slice = log.read_from(1); // the first kept event
        assert_eq!(slice.events.len(), 2);
        assert!(matches!(&slice.events[0], AgentEvent::TokenDelta { text } if text == "1"));
    }

    #[test]
    fn a_removed_return_to_the_empty_path_comes_back() {
        let log = EventLog::new(1);
        log.append(marker(&["a"]));
        log.append(marker(&[]));
        log.append(delta("1"));
        let slice = log.read_from(0);
        assert_eq!(slice.events.len(), 2);
        assert!(matches!(&slice.events[0], AgentEvent::BranchChanged { path } if path.is_empty()));
    }

    #[tokio::test]
    async fn a_slow_subscriber_gets_the_marker_after_a_gap() {
        let log = Arc::new(EventLog::new(2));
        log.append(delta("0"));
        let mut sub = log.subscribe(0);
        assert!(matches!(
            sub.next().await,
            Some(AgentEvent::TokenDelta { text }) if text == "0"
        ));
        log.append(marker(&["a"]));
        log.append(delta("1"));
        log.append(delta("2"));
        log.append(done()); // ring now [2, done]
        let got: Vec<_> = sub.collect().await;
        assert_eq!(got.len(), 3, "got {got:?}");
        assert!(matches!(&got[0], AgentEvent::BranchChanged { path } if path == &["a"]));
        assert!(matches!(&got[1], AgentEvent::TokenDelta { text } if text == "2"));
    }
}
