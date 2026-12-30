//! The floor that keeps each tool round of a branch together. A branch is a
//! `ParallelAgent` branch or a `GraphAgent` node.
//!
//! The floor is a synchronous state machine. It takes the events of the
//! branches in arrival order and gives them back in yield order. One branch
//! at a time holds the floor, from the first semantic item of a model
//! response to the last result of the calls of that response. The events of
//! the other branches wait in a queue until the floor is released.

use std::collections::VecDeque;

use crate::session::CANCELLED_TOOL_CALL_TEXT;
use crate::{AgentEvent, BranchTracker, ContentPart, Item};

/// One entry of a branch: an event, or the end marker of the branch stream.
#[derive(Debug)]
enum Entry {
    /// An event of the branch.
    Event(AgentEvent),
    /// The branch stream ended.
    End,
}

/// A call that has no result yet.
#[derive(Debug)]
struct OpenCall {
    /// The id of the call.
    call_id: String,
    /// The path of the call in the stream of its branch.
    path: Vec<String>,
}

/// The floor state of a merge of `ParallelAgent` branches or of `GraphAgent`
/// nodes.
#[derive(Debug)]
pub(crate) struct BranchFloor {
    /// The branch index that holds the floor.
    floor: Option<usize>,
    /// The calls of each branch with no answer yet, in call order.
    open: Vec<Vec<OpenCall>>,
    /// The path in the stream of each branch, in yield order.
    inner: Vec<BranchTracker>,
    /// The entries of each branch that wait, each with its arrival number.
    queue: Vec<VecDeque<(u64, Entry)>>,
    /// The next arrival number.
    next_seq: u64,
    /// The end marker of the branch was processed.
    ended: Vec<bool>,
    /// The branch that held the floor last, for the trace of a hand-over.
    last_holder: Option<usize>,
}

impl BranchFloor {
    /// Make a floor for `branches` branches. No branch holds the floor.
    pub(crate) fn new(branches: usize) -> Self {
        Self {
            floor: None,
            open: (0..branches).map(|_| Vec::new()).collect(),
            inner: vec![BranchTracker::new(); branches],
            queue: (0..branches).map(|_| VecDeque::new()).collect(),
            next_seq: 0,
            ended: vec![false; branches],
            last_holder: None,
        }
    }

    /// Take one event of branch `i`, in arrival order. Append to `out` the
    /// events that can be yielded now, in order, each with its branch index.
    pub(crate) fn offer(&mut self, i: usize, ev: AgentEvent, out: &mut Vec<(usize, AgentEvent)>) {
        self.accept(i, Entry::Event(ev), out);
    }

    /// Take the end marker of branch `i`. Append to `out` the events that can
    /// be yielded now, in order, each with its branch index.
    pub(crate) fn end(&mut self, i: usize, out: &mut Vec<(usize, AgentEvent)>) {
        self.accept(i, Entry::End, out);
    }

    /// Flush the floor at a cancel. Append to `out` the events of the branch
    /// that holds the floor, each queued round in arrival order, and a
    /// synthetic result for each call that has no result. Afterwards the floor
    /// is idle.
    pub(crate) fn cancel(&mut self, out: &mut Vec<(usize, AgentEvent)>) {
        tracing::debug!(
            target: "paigasus::core::workflow",
            queued = self.queued_len(),
            "floor flushed on cancel"
        );
        loop {
            match self.floor {
                Some(f) => {
                    if let Some((_, entry)) = self.queue[f].pop_front() {
                        self.process(f, entry, out);
                    } else {
                        self.close(f, out);
                    }
                }
                None => {
                    let Some(b) = self.oldest_queued() else {
                        return;
                    };
                    if let Some((_, entry)) = self.queue[b].pop_front() {
                        self.process(b, entry, out);
                    }
                }
            }
        }
    }

    /// `true` if no branch holds the floor, no entry waits and no call is open.
    pub(crate) fn is_idle(&self) -> bool {
        self.floor.is_none()
            && self.queue.iter().all(VecDeque::is_empty)
            && self.open.iter().all(Vec::is_empty)
    }

    /// The number of entries that wait, over all branches.
    pub(crate) fn queued_len(&self) -> usize {
        self.queue.iter().map(VecDeque::len).sum()
    }

    /// The synthetic result for a call that its branch left with no result.
    pub(crate) fn synthetic_result(call_id: String) -> AgentEvent {
        AgentEvent::ToolOutputItem {
            item: Item::ToolResult {
                call_id,
                content: vec![ContentPart::Text {
                    text: CANCELLED_TOOL_CALL_TEXT.to_owned(),
                }],
            },
        }
    }

    /// Give the entry an arrival number, then process it now or queue it.
    fn accept(&mut self, i: usize, entry: Entry, out: &mut Vec<(usize, AgentEvent)>) {
        debug_assert!(
            !self.ended[i],
            "an entry for branch {i} after its end marker"
        );
        debug_assert!(
            !matches!(self.queue[i].back(), Some((_, Entry::End))),
            "an entry for branch {i} after its queued end marker"
        );
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.can_process(i) && self.queue[i].is_empty() {
            self.process(i, entry, out);
            self.pump(out);
        } else {
            self.queue[i].push_back((seq, entry));
        }
        debug_assert!(
            self.open
                .iter()
                .enumerate()
                .all(|(b, calls)| calls.is_empty() || self.floor == Some(b)),
            "a branch with open calls does not hold the floor"
        );
        debug_assert!(
            self.floor
                .is_none_or(|f| !(self.ended[f] && self.queue[f].is_empty())),
            "an ended branch with no queued entries holds the floor"
        );
    }

    /// `true` if the floor lets branch `i` process an entry.
    fn can_process(&self, i: usize) -> bool {
        self.floor.is_none() || self.floor == Some(i)
    }

    /// Process queued entries until no queued entry can be processed.
    fn pump(&mut self, out: &mut Vec<(usize, AgentEvent)>) {
        loop {
            let next = match self.floor {
                Some(f) => (!self.queue[f].is_empty()).then_some(f),
                None => self.oldest_queued(),
            };
            let Some(b) = next else { return };
            let Some((_, entry)) = self.queue[b].pop_front() else {
                return;
            };
            self.process(b, entry, out);
        }
    }

    /// The branch whose first queued entry arrived first, if an entry waits.
    fn oldest_queued(&self) -> Option<usize> {
        self.queue
            .iter()
            .enumerate()
            .filter_map(|(b, q)| q.front().map(|(seq, _)| (*seq, b)))
            .min()
            .map(|(_, b)| b)
    }

    /// The process step for one entry of branch `i`.
    fn process(&mut self, i: usize, entry: Entry, out: &mut Vec<(usize, AgentEvent)>) {
        let ev = match entry {
            Entry::End => {
                self.close(i, out);
                self.ended[i] = true;
                return;
            }
            Entry::Event(ev) => ev,
        };

        // A nested agent can send a marker in a tool round. The marker must
        // not release the floor there.
        if self.inner[i].observe(&ev) {
            out.push((i, ev));
            return;
        }

        // 1. Take the floor.
        if matches!(
            ev,
            AgentEvent::ModelUsage { .. }
                | AgentEvent::MessageOutput { .. }
                | AgentEvent::ToolCallItem { .. }
                | AgentEvent::HandoffItem { .. }
        ) {
            if self.floor != Some(i) && self.last_holder != Some(i) && self.queued_len() > 0 {
                tracing::debug!(
                    target: "paigasus::core::workflow",
                    from = ?self.last_holder,
                    to = i,
                    queued = self.queued_len(),
                    "floor moved to another branch"
                );
            }
            self.floor = Some(i);
            self.last_holder = Some(i);
        }

        // 2. Track the calls.
        match &ev {
            AgentEvent::ToolCallItem {
                item: Item::ToolCall { call_id, .. },
            } => self.open[i].push(OpenCall {
                call_id: call_id.clone(),
                path: self.inner[i].path().to_vec(),
            }),
            AgentEvent::ToolOutputItem {
                item: Item::ToolResult { call_id, .. },
            } => self.answer(i, call_id),
            AgentEvent::RunDeferred { calls, .. } => {
                for call in calls {
                    self.answer(i, call.call_id());
                }
            }
            _ => {}
        }

        let terminal = ev.is_terminal();
        let is_result = matches!(ev, AgentEvent::ToolOutputItem { .. });
        let keeps_floor = matches!(
            ev,
            AgentEvent::ModelUsage { .. }
                | AgentEvent::MessageOutput { .. }
                | AgentEvent::ToolCallItem { .. }
                | AgentEvent::ToolOutputItem { .. }
                | AgentEvent::HandoffItem { .. }
        );

        // 3. Yield the event, unless the branch's event is swallowed.
        let swallowed = matches!(
            ev,
            AgentEvent::RunStarted { .. }
                | AgentEvent::RunCompleted { .. }
                | AgentEvent::RunFailed { .. }
        );
        if !swallowed {
            out.push((i, ev));
        }

        // 4. A terminal event closes the open calls and releases the floor.
        if terminal {
            self.close(i, out);
            return;
        }

        // 5. Release the floor at the end of the round.
        if self.floor == Some(i) && self.open[i].is_empty() && (is_result || !keeps_floor) {
            self.floor = None;
        }
    }

    /// Remove an open call of branch `i`. Two inner branches can use one id at
    /// the same time, so a call at the present path goes first. A custom merge
    /// can also answer the call of its child at its own path.
    fn answer(&mut self, i: usize, call_id: &str) {
        let path = self.inner[i].path();
        let open = &mut self.open[i];
        let at = open
            .iter()
            .position(|c| c.call_id == call_id && c.path == path)
            .or_else(|| open.iter().position(|c| c.call_id == call_id));
        if let Some(at) = at {
            open.remove(at);
        }
    }

    /// Append a synthetic result for each open call of branch `i`, in call
    /// order, then release the floor if branch `i` holds it.
    ///
    /// The branch can be at a different path now, so a marker gives each result
    /// the path of its call. The last marker restores the present path, because
    /// events of the branch can follow.
    fn close(&mut self, i: usize, out: &mut Vec<(usize, AgentEvent)>) {
        let present = self.inner[i].path();
        let mut sent = present.to_vec();
        for OpenCall { call_id, path } in std::mem::take(&mut self.open[i]) {
            if path != sent {
                sent.clone_from(&path);
                out.push((i, AgentEvent::BranchChanged { path }));
            }
            out.push((i, Self::synthetic_result(call_id)));
        }
        if sent != present {
            let path = present.to_vec();
            out.push((i, AgentEvent::BranchChanged { path }));
        }
        if self.floor == Some(i) {
            self.floor = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentEvent, ContentPart, Item, PendingToolCall, TokenUsage};

    fn usage() -> AgentEvent {
        AgentEvent::ModelUsage {
            usage: TokenUsage::default(),
        }
    }

    fn msg(agent: &str) -> AgentEvent {
        AgentEvent::MessageOutput {
            item: Item::AssistantMessage {
                content: vec![ContentPart::Text {
                    text: agent.to_owned(),
                }],
                agent: Some(agent.to_owned()),
            },
        }
    }

    fn call(id: &str) -> AgentEvent {
        AgentEvent::ToolCallItem {
            item: Item::ToolCall {
                call_id: id.to_owned(),
                name: "tool".to_owned(),
                args: serde_json::json!({}),
            },
        }
    }

    fn res(id: &str) -> AgentEvent {
        AgentEvent::ToolOutputItem {
            item: Item::ToolResult {
                call_id: id.to_owned(),
                content: vec![ContentPart::Text {
                    text: format!("ok {id}"),
                }],
            },
        }
    }

    fn turn() -> AgentEvent {
        AgentEvent::TurnStarted { turn: 1 }
    }

    fn started() -> AgentEvent {
        AgentEvent::RunStarted {
            agent: "agent".to_owned(),
        }
    }

    fn completed() -> AgentEvent {
        AgentEvent::RunCompleted {
            usage: TokenUsage::default(),
        }
    }

    fn failed() -> AgentEvent {
        AgentEvent::RunFailed {
            error: "boom".to_owned(),
        }
    }

    fn denied() -> AgentEvent {
        AgentEvent::PermissionDenied {
            tool: "tool".to_owned(),
            reason: "no".to_owned(),
        }
    }

    fn delta(text: &str) -> AgentEvent {
        AgentEvent::TokenDelta {
            text: text.to_owned(),
        }
    }

    fn handoff(from: &str, to: &str) -> AgentEvent {
        AgentEvent::HandoffItem {
            from: from.to_owned(),
            to: to.to_owned(),
        }
    }

    fn updated(agent: &str) -> AgentEvent {
        AgentEvent::AgentUpdated {
            agent: agent.to_owned(),
        }
    }

    fn deferred(ids: &[&str]) -> AgentEvent {
        AgentEvent::RunDeferred {
            calls: ids
                .iter()
                .map(|id| {
                    PendingToolCall::new("d", *id, "tool", serde_json::json!({}), "ok?", vec![])
                })
                .collect(),
            usage: TokenUsage::default(),
        }
    }

    fn marker(path: &[&str]) -> AgentEvent {
        AgentEvent::BranchChanged {
            path: path.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn label(ev: &AgentEvent) -> String {
        match ev {
            AgentEvent::BranchChanged { path } => format!("marker:{}", path.join("/")),
            AgentEvent::ModelUsage { .. } => "usage".to_owned(),
            AgentEvent::TurnStarted { .. } => "turn".to_owned(),
            AgentEvent::RunStarted { .. } => "started".to_owned(),
            AgentEvent::RunCompleted { .. } => "completed".to_owned(),
            AgentEvent::RunFailed { .. } => "failed".to_owned(),
            AgentEvent::RunDeferred { .. } => "deferred".to_owned(),
            AgentEvent::PermissionDenied { .. } => "denied".to_owned(),
            AgentEvent::TokenDelta { text } => format!("delta:{text}"),
            AgentEvent::HandoffItem { from, to } => format!("handoff:{from}:{to}"),
            AgentEvent::AgentUpdated { agent } => format!("updated:{agent}"),
            AgentEvent::MessageOutput {
                item: Item::AssistantMessage { agent, .. },
            } => format!("msg:{}", agent.as_deref().unwrap_or("?")),
            AgentEvent::ToolCallItem {
                item: Item::ToolCall { call_id, .. },
            } => format!("call:{call_id}"),
            AgentEvent::ToolOutputItem {
                item: Item::ToolResult { call_id, content },
            } => {
                let cancel = matches!(
                    content.as_slice(),
                    [ContentPart::Text { text }] if text == crate::session::CANCELLED_TOOL_CALL_TEXT
                );
                if cancel {
                    format!("res:{call_id}:cancel")
                } else {
                    format!("res:{call_id}")
                }
            }
            other => format!("{other:?}"),
        }
    }

    fn feed(
        floor: &mut BranchFloor,
        steps: &[(usize, Option<AgentEvent>)],
    ) -> Vec<(usize, AgentEvent)> {
        let mut out = Vec::new();
        for (i, step) in steps {
            match step {
                Some(ev) => floor.offer(*i, ev.clone(), &mut out),
                None => floor.end(*i, &mut out),
            }
        }
        out
    }

    fn labels(out: &[(usize, AgentEvent)]) -> Vec<(usize, String)> {
        out.iter().map(|(i, ev)| (*i, label(ev))).collect()
    }

    fn want(items: &[(usize, &str)]) -> Vec<(usize, String)> {
        items.iter().map(|(i, s)| (*i, (*s).to_owned())).collect()
    }

    const A: usize = 0;
    const B: usize = 1;
    const C: usize = 2;

    #[test]
    fn sibling_message_waits_until_the_last_result() {
        let mut floor = BranchFloor::new(2);
        let head = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(msg("a"))),
                (B, Some(msg("b"))),
                (A, Some(call("a1"))),
                (A, Some(call("a2"))),
                (B, Some(completed())),
            ],
        );
        assert_eq!(floor.queued_len(), 2);
        let tail = feed(&mut floor, &[(A, Some(res("a1"))), (A, Some(res("a2")))]);
        assert_eq!(floor.queued_len(), 0);
        let out: Vec<_> = head.into_iter().chain(tail).collect();
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "msg:a"),
                (A, "call:a1"),
                (A, "call:a2"),
                (A, "res:a1"),
                (A, "res:a2"),
                (B, "msg:b"),
            ])
        );
    }

    #[test]
    fn text_only_response_holds_until_the_next_branch_event() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(msg("a"))),
                (B, Some(msg("b"))),
                (A, Some(turn())),
                (A, None),
                (B, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[(A, "usage"), (A, "msg:a"), (A, "turn"), (B, "msg:b")])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn a_marker_does_not_release_the_floor() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(msg("a"))),
                (B, Some(msg("b"))),
                (A, Some(marker(&["x"]))),
                (A, Some(call("k"))),
                (A, Some(res("k"))),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "msg:a"),
                (A, "marker:x"),
                (A, "call:k"),
                (A, "res:k"),
                (B, "msg:b"),
            ])
        );
    }

    #[test]
    fn a_marker_of_a_waiting_branch_keeps_its_place() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("k"))),
                (B, Some(marker(&["x"]))),
                (B, Some(delta("d"))),
                (B, Some(marker(&[]))),
                (A, Some(res("k"))),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:k"),
                (A, "res:k"),
                (B, "marker:x"),
                (B, "delta:d"),
                (B, "marker:"),
            ])
        );
    }

    #[test]
    fn floor_hands_over_after_the_round() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (B, Some(usage())),
                (A, Some(call("x1"))),
                (B, Some(call("x1"))),
                (A, Some(res("x1"))),
                (B, Some(res("x1"))),
                (A, None),
                (B, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:x1"),
                (A, "res:x1"),
                (B, "usage"),
                (B, "call:x1"),
                (B, "res:x1"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn repeated_call_ids_across_branches() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("call_0"))),
                (B, Some(usage())),
                (B, Some(call("call_0"))),
                (A, Some(res("call_0"))),
                (A, None),
                (B, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:call_0"),
                (A, "res:call_0"),
                (B, "usage"),
                (B, "call:call_0"),
                (B, "res:call_0:cancel"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn stuck_floor_closes_queued_calls_after_them() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("a1"))),
                (B, Some(usage())),
                (B, Some(call("b1"))),
                (B, Some(failed())),
                (A, Some(res("a1"))),
                (A, Some(msg("a"))),
                (A, None),
                (B, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:a1"),
                (A, "res:a1"),
                (B, "usage"),
                (B, "call:b1"),
                (B, "res:b1:cancel"),
                (A, "msg:a"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn terminal_with_open_calls_releases_at_the_terminal() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("a1"))),
                (A, Some(failed())),
                (B, Some(msg("b"))),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:a1"),
                (A, "res:a1:cancel"),
                (B, "msg:b"),
            ])
        );
    }

    #[test]
    fn end_marker_closes_an_open_call() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("a1"))),
                (B, Some(msg("b"))),
                (A, None),
                (B, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:a1"),
                (A, "res:a1:cancel"),
                (B, "msg:b"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn a_terminal_event_closes_a_call_at_the_path_of_the_call() {
        let mut floor = BranchFloor::new(1);
        let out = feed(
            &mut floor,
            &[
                (A, Some(marker(&["x"]))),
                (A, Some(call("k"))),
                (A, Some(marker(&[]))),
                (A, Some(failed())),
                (A, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "marker:x"),
                (A, "call:k"),
                (A, "marker:"),
                (A, "marker:x"),
                (A, "res:k:cancel"),
                (A, "marker:"),
            ])
        );
        assert!(floor.is_idle());
    }

    /// The stream ends at the path `y` with no terminal event. The result of `y` must
    /// not answer the equal call id of `x`.
    #[test]
    fn a_result_answers_the_call_of_its_own_path() {
        let mut floor = BranchFloor::new(1);
        let out = feed(
            &mut floor,
            &[
                (A, Some(marker(&["x"]))),
                (A, Some(call("k"))),
                (A, Some(marker(&["y"]))),
                (A, Some(call("k"))),
                (A, Some(res("k"))),
                (A, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "marker:x"),
                (A, "call:k"),
                (A, "marker:y"),
                (A, "call:k"),
                (A, "res:k"),
                (A, "marker:x"),
                (A, "res:k:cancel"),
                (A, "marker:y"),
            ])
        );
        assert!(floor.is_idle());
    }

    /// A custom merge can close the call of its child at its own path.
    #[test]
    fn a_result_at_another_path_answers_the_call() {
        let mut floor = BranchFloor::new(1);
        let out = feed(
            &mut floor,
            &[
                (A, Some(marker(&["x"]))),
                (A, Some(call("k"))),
                (A, Some(marker(&[]))),
                (A, Some(res("k"))),
                (A, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[(A, "marker:x"), (A, "call:k"), (A, "marker:"), (A, "res:k"),])
        );
    }

    #[test]
    fn cancel_closes_each_call_at_the_path_of_the_call() {
        let mut floor = BranchFloor::new(2);
        feed(
            &mut floor,
            &[
                (A, Some(marker(&["x"]))),
                (A, Some(call("a1"))),
                (A, Some(marker(&["y"]))),
                (A, Some(call("a2"))),
                (B, Some(msg("b"))),
            ],
        );
        let mut tail = Vec::new();
        floor.cancel(&mut tail);
        assert_eq!(
            labels(&tail),
            want(&[
                (A, "marker:x"),
                (A, "res:a1:cancel"),
                (A, "marker:y"),
                (A, "res:a2:cancel"),
                (B, "msg:b"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn order_and_count_per_branch() {
        let steps: Vec<(usize, Option<AgentEvent>)> = vec![
            (A, Some(started())),
            (B, Some(started())),
            (C, Some(started())),
            (A, Some(turn())),
            (A, Some(delta("a"))),
            (B, Some(turn())),
            (A, Some(usage())),
            (B, Some(delta("b"))),
            (A, Some(msg("a"))),
            (C, Some(turn())),
            (A, Some(call("a1"))),
            (C, Some(usage())),
            (A, Some(call("a2"))),
            (B, Some(usage())),
            (A, Some(denied())),
            (C, Some(msg("c"))),
            (A, Some(res("a1"))),
            (B, Some(call("b1"))),
            (A, Some(res("a2"))),
            (B, Some(res("b1"))),
            (A, Some(turn())),
            (C, Some(completed())),
            (A, Some(usage())),
            (B, Some(turn())),
            (A, Some(msg("a"))),
            (C, None),
            (B, Some(usage())),
            (A, Some(completed())),
            (B, Some(call("b2"))),
            (A, None),
            (B, Some(denied())),
            (B, Some(res("b2"))),
            (B, Some(usage())),
            (B, Some(msg("b"))),
            (B, Some(completed())),
            (B, None),
        ];
        let mut floor = BranchFloor::new(3);
        let out = feed(&mut floor, &steps);
        assert!(floor.is_idle());
        assert_eq!(floor.queued_len(), 0);
        for branch in [A, B, C] {
            let input: Vec<String> = steps
                .iter()
                .filter(|(i, _)| *i == branch)
                .filter_map(|(_, ev)| ev.as_ref())
                .filter(|ev| {
                    !matches!(
                        ev,
                        AgentEvent::RunStarted { .. }
                            | AgentEvent::RunCompleted { .. }
                            | AgentEvent::RunFailed { .. }
                    )
                })
                .map(label)
                .collect();
            let output: Vec<String> = out
                .iter()
                .filter(|(i, _)| *i == branch)
                .map(|(_, ev)| label(ev))
                .collect();
            assert_eq!(output, input, "branch {branch}");
        }
        // Each round is contiguous in the output: no other branch between the
        // `usage` event of a response and its last result.
        let l = labels(&out);
        let pos = |b: usize, s: &str, nth: usize| {
            l.iter()
                .enumerate()
                .filter(|(_, e)| **e == (b, s.to_owned()))
                .nth(nth)
                .map(|(at, _)| at)
                .unwrap()
        };
        // A: the first response (second `usage` of A is the next round).
        // B: the response with `call:b1`, then the response with `call:b2`.
        for (b, first, last) in [
            (A, pos(A, "usage", 0), pos(A, "res:a2", 0)),
            (B, pos(B, "usage", 0), pos(B, "res:b1", 0)),
            (B, pos(B, "usage", 1), pos(B, "res:b2", 0)),
        ] {
            assert!(
                l[first..=last].iter().all(|(i, _)| *i == b),
                "round {first}..{last} of branch {b}"
            );
        }
    }

    #[test]
    fn handoff_layout_stays_together() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("t1"))),
                (B, Some(msg("b"))),
                (A, Some(handoff("a", "x"))),
                (A, Some(res("t1"))),
                (A, Some(updated("x"))),
                (B, None),
                (A, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:t1"),
                (A, "handoff:a:x"),
                (A, "res:t1"),
                (B, "msg:b"),
                (A, "updated:x"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn result_with_unknown_call_id_changes_nothing() {
        let mut floor = BranchFloor::new(2);
        let first = feed(&mut floor, &[(B, Some(res("zz")))]);
        assert!(floor.is_idle());
        let rest = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("a1"))),
                (A, Some(res("a1"))),
                (A, None),
                (B, None),
            ],
        );
        let out: Vec<_> = first.into_iter().chain(rest).collect();
        assert_eq!(
            labels(&out),
            want(&[(B, "res:zz"), (A, "usage"), (A, "call:a1"), (A, "res:a1")])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn same_call_id_twice_in_one_branch_needs_two_results() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("c"))),
                (A, Some(call("c"))),
                (A, Some(res("c"))),
                (B, Some(msg("b"))),
                (A, Some(res("c"))),
                (A, None),
                (B, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:c"),
                (A, "call:c"),
                (A, "res:c"),
                (A, "res:c"),
                (B, "msg:b"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn end_marker_releases_a_text_only_floor() {
        let mut floor = BranchFloor::new(2);
        let head = feed(
            &mut floor,
            &[(A, Some(usage())), (A, Some(msg("a"))), (B, Some(msg("b")))],
        );
        assert_eq!(labels(&head), want(&[(A, "usage"), (A, "msg:a")]));
        let after_end = feed(&mut floor, &[(A, None)]);
        assert_eq!(labels(&after_end), want(&[(B, "msg:b")]));
        assert!(!floor.is_idle());
        let last = feed(&mut floor, &[(B, None)]);
        assert!(last.is_empty());
        assert!(floor.is_idle());
    }

    #[test]
    fn events_after_a_terminal_event_still_flow() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("a1"))),
                (A, Some(completed())),
                (A, Some(msg("a"))),
                (B, Some(msg("b"))),
                (A, None),
                (B, None),
            ],
        );
        // The terminal event closes the open call `a1` with a synthetic result.
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:a1"),
                (A, "res:a1:cancel"),
                (A, "msg:a"),
                (B, "msg:b"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn run_deferred_removes_the_deferred_calls() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("a1"))),
                (A, Some(call("a2"))),
                (B, Some(msg("b"))),
                (A, Some(deferred(&["a1"]))),
                (A, None),
                (B, None),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[
                (A, "usage"),
                (A, "call:a1"),
                (A, "call:a2"),
                (A, "deferred"),
                (A, "res:a2:cancel"),
                (B, "msg:b"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn unknown_result_on_a_held_floor_releases_it() {
        let mut floor = BranchFloor::new(2);
        let out = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (B, Some(msg("b"))),
                (A, Some(res("zz"))),
            ],
        );
        assert_eq!(
            labels(&out),
            want(&[(A, "usage"), (A, "res:zz"), (B, "msg:b")])
        );
    }

    #[test]
    fn cancel_closes_the_floor_round_first_then_each_queued_round() {
        let mut floor = BranchFloor::new(3);
        let head = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(msg("a"))),
                (A, Some(call("a1"))),
                (A, Some(call("a2"))),
                (B, Some(usage())),
                (B, Some(call("b1"))),
                (C, Some(msg("c"))),
                (A, Some(res("a1"))),
            ],
        );
        assert_eq!(
            labels(&head),
            want(&[
                (A, "usage"),
                (A, "msg:a"),
                (A, "call:a1"),
                (A, "call:a2"),
                (A, "res:a1"),
            ])
        );
        let mut tail = Vec::new();
        floor.cancel(&mut tail);
        assert_eq!(
            labels(&tail),
            want(&[
                (A, "res:a2:cancel"),
                (B, "usage"),
                (B, "call:b1"),
                (B, "res:b1:cancel"),
                (C, "msg:c"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn cancel_on_an_idle_floor_yields_nothing() {
        let mut floor = BranchFloor::new(2);
        let mut out = Vec::new();
        floor.cancel(&mut out);
        assert!(out.is_empty());
        assert!(floor.is_idle());
    }

    #[test]
    fn cancel_keeps_swallowed_events_swallowed() {
        let mut floor = BranchFloor::new(2);
        feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("a1"))),
                (B, Some(msg("b"))),
                (B, Some(completed())),
            ],
        );
        let mut tail = Vec::new();
        floor.cancel(&mut tail);
        assert_eq!(labels(&tail), want(&[(A, "res:a1:cancel"), (B, "msg:b")]));
        assert!(floor.is_idle());
    }

    #[test]
    fn cancel_closes_the_floor_then_a_queued_branch_that_ended_with_an_open_call() {
        let mut floor = BranchFloor::new(2);
        let head = feed(
            &mut floor,
            &[
                (A, Some(usage())),
                (A, Some(call("a1"))),
                (B, Some(usage())),
                (B, Some(call("b1"))),
                (B, None),
            ],
        );
        assert_eq!(labels(&head), want(&[(A, "usage"), (A, "call:a1")]));
        assert_eq!(floor.queued_len(), 3);
        let mut tail = Vec::new();
        floor.cancel(&mut tail);
        assert_eq!(
            labels(&tail),
            want(&[
                (A, "res:a1:cancel"),
                (B, "usage"),
                (B, "call:b1"),
                (B, "res:b1:cancel"),
            ])
        );
        assert!(floor.is_idle());
    }

    #[test]
    fn synthetic_result_carries_the_cancel_text() {
        assert_eq!(
            label(&BranchFloor::synthetic_result("k".to_owned())),
            "res:k:cancel"
        );
    }
}
