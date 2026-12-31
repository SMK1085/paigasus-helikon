//! Maps [`AgentEvent`]s onto AG-UI event frames, with bracketing.
//!
//! # Why bracketing lives here
//!
//! `TokenDelta`/`ReasoningDelta` are bare fragments, but AG-UI requires balanced
//! `*_START` … `*_CONTENT` … `*_END` triples, and `STEP_STARTED` has no
//! "turn finished" event to close it. [`EventMapper`] owns those pairings so no
//! transport has to.
//!
//! # Ordering
//!
//! `ToolCallDelta` is emitted while the model stream drains; the matching
//! `ToolCallItem` only afterwards. `TOOL_CALL_START` is therefore derived from the
//! deltas for a call id, and never from `ToolCallItem`, which would put START after
//! the ARGS frames it must precede. Usually the first delta opens the span, with the
//! name it carries (or `"unknown"`). Core gives `name: Some` exactly once per call,
//! but not always on the first delta (`paigasus-helikon-core/src/model.rs`). So when
//! an unnamed delta starts a new occurrence of a reused provider id (see below), the
//! mapper buffers the deltas of that occurrence until one of them carries the name;
//! then START opens the span with that name and the buffered args follow. If no delta
//! carries the name, the item, the result or the run end flushes the span.
//!
//! The item can add to a call whose arguments the deltas did not finish (see "Partial
//! deltas").
//!
//! # Branches
//!
//! A `ParallelAgent` and a `GraphAgent` run branches at the same time, and a
//! `BranchChanged` marker names the source of the events after it. The marker gives no
//! frame. It selects the [`BranchState`] of its path, and each branch has its own open
//! items, its own step and its own calls. So the rules below apply to one branch. Items
//! of two branches can be open at the same time, which AG-UI 1.0 permits.
//!
//! Each frame of a branch has a `subagentRunId`. It is new for each invocation, because
//! AG-UI forbids a second use in one run. The run itself has no such field. The `RUN_*`
//! frames never have it, and the CUSTOM frame of a stopped run also describes the run.
//! No `SUBAGENT_STARTED` goes out, because core has no event for the end of a branch.
//!
//! An event at a path shows that all branches below that path ended. The mapper then
//! closes their open items before the frames of the event. A cut stream can end at the
//! path of a branch, so the end of the run closes the items of all branches.
//!
//! A custom agent that merges streams and sends no markers has one path. Its streams
//! share one state.
//!
//! # One open tool-call span in a branch
//!
//! AG-UI 1.0 permits interleaved calls, but the mapper keeps one open call in a branch.
//! Core's `ToolCallDelta`s for different ids may interleave freely
//! (`paigasus-helikon-core/src/model.rs:56`) and its `ToolCallItem`s carry no ordering
//! guarantee. Reconciling the two is what the tool-call state of [`BranchState`] exists
//! for, and it owes an AG-UI client three things: spans of a branch never overlap, one
//! call id maps to one span, and an id's args reach the client in receipt order inside
//! that span (a client concatenating `TOOL_CALL_ARGS` deltas would otherwise rebuild
//! malformed JSON). Deltas for an id that arrive while another call holds the span are
//! therefore buffered, not interleaved, and replayed when that id takes the span or is
//! flushed.
//!
//! The rule "one call id maps to one span" has two exceptions. A delta for a closed
//! span opens the id again. An item opens it again to complete cut args.
//! In AG-UI 1.0, the args of the second span append to those of the first one.
//!
//! # Call occurrences
//!
//! Provider call ids are unique **at item level** in one model stream (core's
//! accumulator merges deltas by id), but not across a run: Gemini numbers its calls
//! `fc_{n}` per response, so a later turn, or a handoff child, can reuse an id for a
//! different call. Two branches can also use one id at the same time, so each branch
//! keeps its own occurrences. The mapper keys its per-call state on the **AG-UI id**
//! of a call occurrence, not on the provider id. A new occurrence of provider id `x`
//! starts only when the events prove that a new call started: any `ToolCallDelta`
//! for `x` (named or not) when the current occurrence already had its item (the
//! item comes after all deltas of a call), a name-carrying `ToolCallDelta` for `x`
//! when the current occurrence already had one (core gives `name: Some` exactly once
//! per call), a `ToolCallItem` for `x` when the current occurrence already had its
//! item, or the first event for `x`. A name that arrives on a later delta belongs to
//! the occurrence that the earlier unnamed delta started. There is no reset at
//! `TurnStarted`: in a merge with no markers, a sibling's `TurnStarted` can arrive
//! between one call's deltas and its item. The AG-UI ids are unique in the run, also
//! over its branches. The first occurrence of `x` keeps the id `x`; a
//! later one gets `x-n`, with the smallest `n` ≥ 2 that the run has not emitted yet,
//! so an alias never equals a provider id of the run. Every frame of the call
//! (`START`, `ARGS`, `END`, `RESULT`) uses that AG-UI id. A result for a provider id
//! with no occurrence uses the provider id, or the next free `{id}-{n}` when the run
//! already emitted that id, and the run counts the id as used.
//! A `HandoffItem` changes no occurrence and emits no tool-call frame. Core drops the
//! non-transfer calls of a handoff response, so such a call never gets its item, and
//! the handoff child can reuse its provider id. The mapper decides this case lazily.
//! An unnamed `ToolCallDelta` for `x` is held when the current occurrence of `x` had no
//! item and started before the latest `HandoffItem`. Further unnamed deltas for `x`
//! join the held chunks. If a named delta for `x` comes next, and the current
//! occurrence already had a name, it is a new call (core names a call once): it starts
//! a new occurrence, and the held chunks are its first args. If the current occurrence
//! had no name yet, the name is its first name: the held chunks go to the current
//! occurrence, in order, and it goes on as one span. One case stays ambiguous: a
//! dropped call of a handoff response never got its name, and the child reuses its id.
//! The child's first name then attaches to the dropped call. A handoff child has the
//! path of its parent, and the events have no response tag to tell them apart. If the
//! `ToolCallItem` for `x` comes first, the held chunks belong to the
//! current occurrence and go to it, in order, before the item. A result for `x` or the
//! end of the branch also gives the held chunks to the current occurrence. So in a merge
//! with no markers, a sibling's unfinished call keeps its span and its id across a
//! handoff. The transfer call had its item, so the transfer result uses its AG-UI id.
//! The parent's dropped call is flushed when the branch ends, if it is still buffered.
//! Accepted limit: a dropped call of a handoff response can stream only unnamed deltas
//! before the handoff, and the child can then reuse its id and send the first name. The
//! mapper emits two spans with one id, as `main` does: a delta for a closed span opens
//! the same id again. Events carry no response tag to tell this apart.
//! Each request gets a new mapper. The tool call ids of the request history count as
//! used, so a call of a new run never takes the id of an earlier call of the thread.
//!
//! # Message ids
//!
//! AG-UI 1.0 makes a `messageId` unique in its thread, and the server keeps nothing
//! between two runs. So each mapper puts a random UUID into its message ids. A text
//! message, a reasoning message and a tool result each take one id. A text message
//! that a finished item continues keeps its id (see "Partial deltas").
//!
//! A `helikon.approval` frame carries two ids. `tool_call_id` is the AG-UI id of the
//! current occurrence: it links the approval to the call's span. `call_id` is the
//! provider id: it matches `RunDeferred.calls[].call_id`. The frame is only for clients
//! that read it. A client answers the interrupts in `RUN_FINISHED`, which use the AG-UI
//! id as `toolCallId`.
//!
//! # A resumed run
//!
//! The result of an approved call goes to the span of the interrupted run. So
//! [`EventMapper::resume`] gives the mapper the ids of that run. They go to the state of
//! the run itself, because a workflow agent cannot resume a call.
//!
//! # Partial deltas
//!
//! After a cancel or a timeout, the workflow agents yield no deltas. They continue to
//! yield finished messages and call items with the full content. The mapper then sends
//! only the missing part. It does not read if the run was cut, so a late reader gets the
//! same frames.
//!
//! For a message, a [`BranchLedger`] compares the deltas of the branch with the finished
//! text. When they are the start of that text, the rest goes to the message of the last
//! text delta, under the same id. AG-UI 1.0 permits a second `TEXT_MESSAGE_START` for an
//! id, and the content appends. A text that the deltas do not explain is a new message.
//! The answer of a workflow agent gives no frame if it repeats the text of a branch. The
//! `branch_ledger` module gives the limits of this match.
//!
//! For a call, the id connects the deltas to the item. The mapper adds to the args only
//! when the item has the name of the call, and no other call of the same provider id was
//! replaced before its item came. Else the item adds nothing to a call that has deltas.
//! A blank text is complete for a call with no arguments. A second span for a closed
//! call uses the same `toolCallId`, so a client must not read it as a new call. If no
//! delta of a cut call went out yet, the call gets the args of the item.
//!
//! Limits of this:
//!
//! - In a merge with no markers, two streams A and B can use one provider id and one tool
//!   name. The call of A has deltas and no item yet. The call of B has an item and no
//!   deltas. The mapper can then complete the call of A with the args of B. The later
//!   item of A becomes a new call with its own id.
//! - A cut call whose deltas never gave its name keeps its cut args.
//! - Core drops a call of a handoff response, and the handoff child can reuse its
//!   provider id. After a cut, the call of the child has an item and no deltas. The item
//!   then goes to the dropped call: it completes the args if the names are equal, and
//!   else the client does not see the call of the child.
//! - Args that went out and contradict the item stay as they are. The mapper writes a
//!   debug log.
//! - Reasoning text that a cut stopped stays cut.

use std::collections::{HashMap, HashSet};

use paigasus_helikon_core::{AgentEvent, BranchTracker, ContentPart, Item};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{
    agui::{interrupt::InterruptedRun, json_tail::json_tail, types::event},
    branch_ledger::{is_below, BranchLedger, Finished},
};

/// The text of `RUN_ERROR` for a failed run. The detail goes to the log.
const PUBLIC_RUN_FAILED: &str = "the run failed";

/// The text of `RUN_ERROR` for a run whose stream had no terminal event.
const PUBLIC_RUN_NO_TERMINAL: &str = "the run ended before producing a terminal event";

/// Which text-like pair is currently open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum OpenText {
    /// No text or thinking block is open.
    #[default]
    None,
    /// A `TEXT_MESSAGE_START` … `TEXT_MESSAGE_END` pair is open.
    Message,
    /// A `REASONING_START` … `REASONING_END` pair is open.
    Thinking,
}

/// Which text-like pair [`BranchState::open_text`] should open. Two variants, not
/// [`OpenText`]'s three — opening "no block" is not a request this method can be asked
/// to satisfy, so the type itself rules that call out rather than the body handling it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextKind {
    /// Open a `TEXT_MESSAGE_START` … `TEXT_MESSAGE_END` pair.
    Message,
    /// Open a `REASONING_START` … `REASONING_END` pair.
    Thinking,
}

/// One occurrence of a provider call id: one tool call of the run.
#[derive(Debug, Clone)]
struct Occurrence {
    /// The AG-UI `toolCallId` of this occurrence: the provider id, or `{id}-{n}`.
    agui_id: String,
    /// Whether a `ToolCallDelta` with `name: Some(..)` was seen for this occurrence.
    named: bool,
    /// Whether the `ToolCallItem` of this occurrence was seen.
    item_seen: bool,
    /// The number of `HandoffItem`s that the branch had seen when this occurrence
    /// started. An unnamed delta for an occurrence that started before the latest
    /// `HandoffItem` and had no item is held (see the module doc).
    handoffs_before: u32,
}

/// Stateful `AgentEvent` → AG-UI frame mapper for exactly one run.
pub(crate) struct EventMapper {
    run: RunState,
    /// The path of the present event.
    tracker: BranchTracker,
    /// The state of each path that had an event, in the order of the first event. An
    /// event at a path removes the states below it.
    branches: Vec<(Vec<String>, BranchState)>,
    /// The number of branch invocations that got a `subagentRunId`.
    next_branch: u32,
    /// Whether the run already ended with `RUN_FINISHED` or `RUN_ERROR`.
    ended: bool,
}

/// The state that all branches of a run share: the ids, which must be unique in the
/// run, and the text ledger.
struct RunState {
    /// Client-supplied (or generated) thread id, echoed in `RUN_STARTED`/`RUN_FINISHED`.
    thread_id: String,
    /// Client-supplied (or generated) run id, echoed in `RUN_STARTED`/`RUN_FINISHED`.
    run_id: String,
    /// Client-supplied id of the run that started this one, for `RUN_STARTED`.
    parent_run_id: Option<String>,
    /// The part of each message id and each `subagentRunId` that is unique for this run.
    message_prefix: String,
    /// Monotonic counter behind the message ids.
    next_message: u32,
    /// Every AG-UI id that this run already gave to an occurrence, and each tool call
    /// id of the request history. An alias is never one of these, so it never equals a
    /// provider id that the run emitted.
    used_ids: HashSet<String>,
    /// Finds the part of a finished message that no delta carried.
    ledger: BranchLedger,
}

/// The state of one invocation of a branch. The run itself is the branch with the empty
/// path.
#[derive(Default)]
struct BranchState {
    /// The `subagentRunId` of each frame. `None` for the run itself.
    subagent_run_id: Option<String>,
    /// Which text-like pair (message or thinking) is currently open, if any.
    open_text: OpenText,
    /// Id of the currently-open text or thinking message.
    current_message: String,
    /// Id of the text message that got the last text delta. The rest of a cut message
    /// continues it.
    last_text: String,
    /// Id of the last streamed or continued text message of this turn, or empty. A tool
    /// call names it as its parent. Never a reasoning message: a client puts the call
    /// into the parent.
    parent_message: String,
    /// The args that went out for each AG-UI id that has no item yet.
    sent_args: HashMap<String, String>,
    /// The provider ids for which an occurrence was replaced before its item came. A
    /// later item can then belong to either occurrence.
    replaced_ids: HashSet<String>,
    /// Provider call id → its latest occurrence. A provider id can repeat in one run
    /// (see the module doc), so every other per-call field is keyed on the
    /// occurrence's AG-UI id instead.
    current: HashMap<String, Occurrence>,
    /// AG-UI id of the call currently being streamed — has an open `TOOL_CALL_START`
    /// and no `TOOL_CALL_END` yet. `None` if no call is currently open.
    open_call: Option<String>,
    /// Tool name per AG-UI call id, recorded from whichever `ToolCallDelta` first
    /// carries one. Only one delta of a call carries `name`, but the delta that finally
    /// opens that call's span may be a continuation (its buffer resuming, or a
    /// revisit), so the name has to be remembered rather than read off the delta at
    /// hand — otherwise those spans render as `"unknown"`.
    call_names: HashMap<String, String>,
    /// AG-UI call id → the text message of its turn, recorded when the call starts. A
    /// buffered call can open after a new turn began.
    call_parents: HashMap<String, String>,
    /// Calls whose deltas arrived while a *different* call was open, or while the
    /// call waits for its name (see `awaiting_name`): `(AG-UI id, accumulated args)`.
    /// The mapper keeps one open tool-call span in a branch, while core's
    /// `ToolCallDelta`s for different ids may interleave freely
    /// (`paigasus-helikon-core/src/model.rs:56`) — buffering instead of closing and
    /// resuming preserves every args chunk exactly once and never emits an unmatched
    /// `TOOL_CALL_END`. A `Vec`, not a map, so flush order is deterministic.
    buffered_calls: Vec<(String, String)>,
    /// AG-UI call ids whose span has been emitted *and* closed. A `ToolCallItem`
    /// arrives long after the deltas it describes, by which time the call's span may already
    /// be closed — by its own delta path or by a foreign event that interrupted it.
    /// Without this record the item's arm cannot tell "already rendered" from "never
    /// streamed, synthesize it", and emits a second complete span for one call.
    completed_calls: HashSet<String>,
    /// AG-UI ids of the occurrences of a reused provider id that an unnamed delta
    /// started, and that no delta has named yet. Their deltas are buffered, so that
    /// `TOOL_CALL_START` carries the name that arrives on a later delta.
    awaiting_name: HashSet<String>,
    /// Whether a `STEP_STARTED` is currently unmatched.
    step_open: bool,
    /// The number of `HandoffItem`s that the branch has seen.
    handoffs_seen: u32,
    /// Held unnamed args chunks per provider id: `(provider id, chunks)`. The next
    /// named delta for that id (a new call) or the next item, result or branch end
    /// (the current occurrence) decides where they go. A `Vec` for a deterministic
    /// flush order.
    held_chunks: Vec<(String, String)>,
}

impl EventMapper {
    /// Create a mapper for one run.
    // Constructed by the AG-UI SSE endpoint (SMA-461 Task 6, src/agui/sse.rs) and the
    // AG-UI WebSocket endpoint (SMA-461 Task 7, src/agui/ws.rs), one per run in both.
    ///
    /// `history_call_ids` are the tool call ids that the thread already used.
    pub(crate) fn new(
        thread_id: String,
        run_id: String,
        parent_run_id: Option<String>,
        history_call_ids: HashSet<String>,
    ) -> Self {
        Self {
            run: RunState {
                thread_id,
                run_id,
                parent_run_id,
                message_prefix: Uuid::new_v4().to_string(),
                next_message: 0,
                used_ids: history_call_ids,
                ledger: BranchLedger::new(),
            },
            tracker: BranchTracker::new(),
            branches: Vec::new(),
            next_branch: 0,
            ended: false,
        }
    }

    /// The `RUN_STARTED` frame of this run.
    pub(crate) fn run_started(&self) -> Value {
        let run = &self.run;
        event::run_started(&run.thread_id, &run.run_id, run.parent_run_id.as_deref())
    }

    /// Continue the ids of `run`: its calls have their spans, and no new call can use
    /// one of its ids.
    pub(crate) fn resume(&mut self, run: &InterruptedRun) {
        self.run
            .used_ids
            .extend(run.used_tool_call_ids().iter().cloned());
        // Only an agent that is not in a branch can resume a call.
        let at = self.branch_at(&[]);
        let root = &mut self.branches[at].1;
        for interrupt in run.interrupts() {
            root.completed_calls.insert(interrupt.tool_call_id.clone());
            root.current.insert(
                interrupt.call_id.clone(),
                Occurrence {
                    agui_id: interrupt.tool_call_id.clone(),
                    named: true,
                    item_seen: true,
                    handoffs_before: 0,
                },
            );
        }
    }

    /// The tool call ids that no new call of the thread can use.
    pub(crate) fn used_ids(&self) -> &HashSet<String> {
        &self.run.used_ids
    }

    /// The AG-UI id of the current occurrence of provider id `call_id`. The present
    /// branch has priority, then the branch that came first. With no occurrence, this
    /// is `call_id` itself.
    ///
    /// The transport asks for the ids of a `RunDeferred`. The contract of
    /// `AgentEvent::BranchChanged` forbids that event in a branch, so the calls are in
    /// the present branch. The search in the other branches is a tolerance for a custom
    /// agent that breaks this rule.
    pub(crate) fn agui_id_of(&self, call_id: &str) -> String {
        let present = self.tracker.path();
        let (first, others): (Vec<_>, Vec<_>) =
            self.branches.iter().partition(|(path, _)| path == present);
        first
            .into_iter()
            .chain(others)
            .find_map(|(_, branch)| branch.current.get(call_id))
            .map_or_else(|| call_id.to_owned(), |occ| occ.agui_id.clone())
    }

    /// The last frames of a run that waits for a decision about `interrupts`.
    pub(crate) fn interrupted(&mut self, interrupts: Vec<Value>) -> Vec<Value> {
        let mut out = Vec::new();
        self.end(&mut out);
        out.push(event::run_interrupted(
            &self.run.thread_id,
            &self.run.run_id,
            interrupts,
        ));
        out
    }

    /// The last frames of a run that ends with an error of the server.
    pub(crate) fn failed(&mut self, code: &str, message: &str) -> Vec<Value> {
        let mut out = Vec::new();
        self.end(&mut out);
        out.push(event::run_error(code, message));
        out
    }

    /// Map one event, emitting any bracketing frames it implies.
    // Called per event by both the AG-UI SSE endpoint (SMA-461 Task 6) and the AG-UI
    // WebSocket endpoint (SMA-461 Task 7) as each drains an `Agent` run.
    pub(crate) fn push(&mut self, ev: &AgentEvent) -> Vec<Value> {
        if self.tracker.observe(ev) {
            return Vec::new();
        }
        let path = self.tracker.path().to_vec();
        let mut out = Vec::new();
        if !self.map_run_event(ev, &mut out) {
            self.close_below(&path, &mut out);
            let at = self.branch_at(&path);
            let branch = &mut self.branches[at].1;
            let mut frames = branch.map_event(&path, ev, &mut self.run);
            branch.attribute(&mut frames);
            out.append(&mut frames);
        }
        self.run.ledger.note(&path, ev);
        out
    }

    /// Map an event of the run itself. `false` if the event belongs to its branch.
    ///
    /// A terminal event ends the run at each path, because a cut stream can end at the
    /// path of a branch. So its frames have no `subagentRunId`.
    fn map_run_event(&mut self, ev: &AgentEvent, out: &mut Vec<Value>) -> bool {
        match ev {
            AgentEvent::RunStarted { .. } => {
                out.push(self.run_started());
            }
            AgentEvent::RunCompleted { .. } => {
                self.end(out);
                out.push(event::run_finished(&self.run.thread_id, &self.run.run_id));
            }
            // A stop is a controlled end, not a failure and not a success. AG-UI 1.0
            // has the outcome `cancelled` for it. The CUSTOM frame before it carries
            // the reason and usage.
            AgentEvent::RunStopped { .. } => {
                self.end(out);
                out.push(custom("helikon.run_stopped", ev));
                out.push(event::run_cancelled(&self.run.thread_id, &self.run.run_id));
            }
            AgentEvent::RunFailed { error } => {
                self.end(out);
                // The text can name internal hosts or hold a vendor's answer, so the
                // client gets a fixed text.
                tracing::error!(
                    target: "paigasus::runtime_agentcore::agui",
                    thread_id = ?self.run.thread_id,
                    run_id = ?self.run.run_id,
                    ?error,
                    "the run failed"
                );
                out.push(event::run_error("AGENT_ERROR", PUBLIC_RUN_FAILED));
            }
            // The transport handles this event when interrupts are on. In the other
            // case nobody can answer, and the run must not look like a success.
            AgentEvent::RunDeferred { .. } => {
                out.extend(self.failed(
                    "AGENT_ERROR",
                    "a tool call waits for an approval, and this route has no interrupts",
                ));
            }
            _ => return false,
        }
        true
    }

    /// End a run whose stream had no terminal event: close each open pair and emit
    /// `RUN_ERROR`, because AG-UI 1.0 demands a terminal event. A no-op after a terminal
    /// event.
    // Called by both the AG-UI SSE endpoint (SMA-461 Task 6) and the AG-UI WebSocket
    // endpoint (SMA-461 Task 7) once their channel from the underlying `Agent` stream
    // closes, in case that stream ended without a terminal event (e.g. a misbehaving
    // agent, or a connection dropped mid-run).
    pub(crate) fn finish(&mut self) -> Vec<Value> {
        let mut out = Vec::new();
        let ended = self.ended;
        self.end(&mut out);
        if !ended {
            tracing::warn!(
                target: "paigasus::runtime_agentcore::agui",
                thread_id = ?self.run.thread_id,
                run_id = ?self.run.run_id,
                "the event stream of the agent ended with no terminal event"
            );
            out.push(event::run_error("AGENT_ERROR", PUBLIC_RUN_NO_TERMINAL));
        }
        out
    }

    /// The index in `branches` of the state of `path`. The first event of a branch
    /// makes it, with a new `subagentRunId`: AG-UI forbids a second use of the id in a
    /// run.
    fn branch_at(&mut self, path: &[String]) -> usize {
        if let Some(at) = self.branches.iter().position(|(known, _)| known == path) {
            return at;
        }
        let mut branch = BranchState::default();
        if !path.is_empty() {
            branch.subagent_run_id = Some(format!(
                "sub-{}-{}",
                self.run.message_prefix, self.next_branch
            ));
            self.next_branch += 1;
        }
        self.branches.push((path.to_vec(), branch));
        self.branches.len() - 1
    }

    /// Close and remove the branches below `path`. An event at `path` proves that they
    /// ended.
    fn close_below(&mut self, path: &[String], out: &mut Vec<Value>) {
        while let Some(at) = self
            .branches
            .iter()
            .position(|(other, _)| is_below(other, path))
        {
            let (_, mut branch) = self.branches.remove(at);
            branch.close(out);
        }
    }

    /// Close every open item of every branch, in the order of the first events.
    fn close_all(&mut self, out: &mut Vec<Value>) {
        for (_, branch) in &mut self.branches {
            branch.close(out);
        }
    }

    /// Close every open item before the last frame of the run.
    fn end(&mut self, out: &mut Vec<Value>) {
        self.close_all(out);
        self.ended = true;
    }
}

impl RunState {
    /// Allocate the next message id. It is unique in the thread (see the module doc).
    fn new_message_id(&mut self) -> String {
        let id = format!("msg-{}-{}", self.message_prefix, self.next_message);
        self.next_message += 1;
        id
    }

    /// The first AG-UI id for provider id `call_id` that the run has not used:
    /// `call_id` itself, else `{call_id}-{n}` with the smallest `n` ≥ 2 that is not
    /// used. It does not mark the id as used.
    fn unused_id(&self, call_id: &str) -> String {
        if self.used_ids.contains(call_id) {
            (2u64..)
                .map(|n| format!("{call_id}-{n}"))
                .find(|alias| !self.used_ids.contains(alias))
                .expect("an unbounded range always yields an unused alias")
        } else {
            call_id.to_owned()
        }
    }
}

impl BranchState {
    /// Add the source to finished frames of this branch.
    fn attribute(&self, frames: &mut [Value]) {
        if let Some(id) = &self.subagent_run_id {
            for frame in frames {
                frame["subagentRunId"] = Value::String(id.clone());
            }
        }
    }

    /// The frames of one event at `path`, the path of this branch.
    fn map_event(&mut self, path: &[String], ev: &AgentEvent, run: &mut RunState) -> Vec<Value> {
        let mut out = Vec::new();
        match ev {
            AgentEvent::TurnStarted { .. } => {
                self.close_text(&mut out);
                // A tool-call span must not cross the `STEP_FINISHED`/`STEP_STARTED`
                // boundary below — it would close inside the *next* step.
                self.close_call(&mut out);
                self.close_step(&mut out);
                self.parent_message.clear();
                self.step_open = true;
                out.push(event::step_started("turn"));
            }
            AgentEvent::TokenDelta { text } => {
                self.close_call(&mut out);
                self.open_text(TextKind::Message, run, &mut out);
                if !text.is_empty() {
                    run.ledger.push(path, text);
                    self.last_text.clone_from(&self.current_message);
                    out.push(event::text_message_content(&self.current_message, text));
                }
            }
            AgentEvent::ReasoningDelta { text } => {
                self.close_call(&mut out);
                self.open_text(TextKind::Thinking, run, &mut out);
                if !text.is_empty() {
                    out.push(event::reasoning_message_content(
                        &self.current_message,
                        text,
                    ));
                }
            }
            AgentEvent::ToolCallDelta {
                call_id,
                name,
                args_delta,
            } => {
                self.close_text(&mut out);
                if name.is_none() && self.holds_chunk(call_id) {
                    // The current occurrence started before the latest handoff and
                    // had no item: the next name or item decides where this goes.
                    match self.held_chunks.iter_mut().find(|(id, _)| id == call_id) {
                        Some(entry) => entry.1.push_str(args_delta),
                        None => self.held_chunks.push((call_id.clone(), args_delta.clone())),
                    }
                } else {
                    // A name after held chunks proves a new call: the held chunks
                    // are its first args, received before this delta.
                    // Exception: if the current occurrence has no name yet, this is
                    // its first name, and the held chunks belong to it. They go out
                    // in one piece with this delta, so the name is known at START.
                    let first_name = self.current.get(call_id).is_some_and(|occ| !occ.named);
                    let mut held = if name.is_some() {
                        self.take_held(call_id)
                    } else {
                        None
                    };
                    let mut args = args_delta.clone();
                    if first_name {
                        if let Some(h) = held.take() {
                            args = format!("{h}{args}");
                        }
                    }
                    let agui_id =
                        self.occurrence_for_delta(call_id, name.is_some(), held.is_some(), run);
                    if let Some(held) = held {
                        self.buffered_calls.push((agui_id.clone(), held));
                    }
                    self.feed_delta(&agui_id, name.as_deref(), &args, &mut out);
                }
            }
            AgentEvent::ToolCallItem { item } => {
                self.close_text(&mut out);
                if let Item::ToolCall {
                    call_id,
                    name,
                    args,
                } = item
                {
                    // Held chunks for this id belong to the current occurrence: the
                    // item comes after all deltas of its call.
                    self.release_held(call_id, &mut out);
                    self.finish_call(call_id, name, args, run, &mut out);
                } else {
                    out.push(custom("helikon.unknown", ev));
                }
            }
            AgentEvent::ToolOutputItem { item } => {
                self.close_text(&mut out);
                if let Item::ToolResult { call_id, .. } = item {
                    self.release_held(call_id, &mut out);
                }
                self.close_call(&mut out);
                if let Item::ToolResult { call_id, content } = item {
                    // The result belongs to the current occurrence of its provider id:
                    // in a sequential flow a result comes before the next call that
                    // could reuse the id. With no occurrence, the result uses the
                    // provider id, or the next free `{id}-{n}` when the run already
                    // emitted that id (for example as the alias of another call). The
                    // run counts the id as used, so a later call with that provider
                    // id gets an alias.
                    let call_id = match self.current.get(call_id) {
                        Some(occ) => occ.agui_id.clone(),
                        None => {
                            let id = run.unused_id(call_id);
                            run.used_ids.insert(id.clone());
                            id
                        }
                    };
                    if let Some(buffered) = self.take_buffered(&call_id) {
                        // Only possible in a merge with no markers: the call is still
                        // buffered. Flush it first, with its name, so its result never
                        // precedes its own span.
                        let name = self.name_of(&call_id).to_owned();
                        self.emit_span(&call_id, &name, &[&buffered], &mut out);
                    }
                    let message_id = run.new_message_id();
                    out.push(event::tool_call_result(
                        &message_id,
                        &call_id,
                        &text_of(content),
                    ));
                } else {
                    out.push(custom("helikon.unknown", ev));
                }
            }
            AgentEvent::MessageOutput { item } => {
                // A message that carries only provider data has no text. Skip it
                // before any other step, so the frames equal those of a stream
                // without this event.
                if item.is_provider_data_only() {
                    return out;
                }
                // Close the open call before emitting anything: a synthesized text
                // triple nested inside an open `TOOL_CALL_START` would break the rule
                // of one open item in a branch.
                self.close_call(&mut out);
                self.finish_message(path, item, run, &mut out);
            }
            AgentEvent::HandoffItem { .. } => {
                // Only a count: the next unnamed delta for an unfinished call is held
                // until a name or an item decides its call (see the module doc).
                self.handoffs_seen += 1;
                out.push(custom("helikon.handoff", ev));
            }
            AgentEvent::AgentUpdated { .. } => out.push(custom("helikon.agent_updated", ev)),
            AgentEvent::GuardrailTriggered { .. } => out.push(custom("helikon.guardrail", ev)),
            AgentEvent::ApprovalRequested { call_id, .. } => {
                // Keep `call_id` as the provider id (it matches
                // `RunDeferred.calls[].call_id`). Add `tool_call_id`, the AG-UI id
                // of the current occurrence, so a client can connect the approval
                // to the call's span.
                let mut frame = custom("helikon.approval", ev);
                if let Some(value) = frame["value"].as_object_mut() {
                    value.insert(
                        "tool_call_id".to_owned(),
                        Value::String(self.agui_id_of(call_id)),
                    );
                }
                out.push(frame);
            }
            AgentEvent::PermissionDenied { .. } => {
                out.push(custom("helikon.permission_denied", ev));
            }
            AgentEvent::RepairStarted { .. } => out.push(custom("helikon.repair", ev)),
            AgentEvent::StructuredOutputFailed { .. } => {
                out.push(custom("helikon.structured_output_failed", ev));
            }
            AgentEvent::UserMessageInjected { .. } => {
                out.push(custom("helikon.user_message_injected", ev));
            }
            // The usage of one model call is for the caller of `RunResult`. AG-UI has no
            // frame for it, and the run-end CUSTOM frames already carry the total usage.
            AgentEvent::ModelUsage { .. } => {}
            // `AgentEvent` is `#[non_exhaustive]`: a variant added to core later must
            // degrade to a lossless CUSTOM event rather than vanish.
            other => out.push(custom("helikon.unknown", other)),
        }
        out
    }

    /// Close the text of a finished message. Send the part of its text that no delta
    /// carried.
    fn finish_message(
        &mut self,
        path: &[String],
        item: &Item,
        run: &mut RunState,
        out: &mut Vec<Value>,
    ) {
        let (text, agent) = match item {
            Item::AssistantMessage { content, agent } => (text_of(content), agent.as_deref()),
            _ => (String::new(), None),
        };
        let finished = if text.is_empty() {
            Finished::Complete
        } else {
            run.ledger.finish(path, &text, agent)
        };
        match finished {
            Finished::Complete | Finished::Answer { repeat: true } => self.close_text(out),
            Finished::Rest { from } if from > 0 => self.continue_message(&text[from..], out),
            Finished::Rest { .. } | Finished::Answer { repeat: false } | Finished::Summary => {
                // Also closes a thinking block that only `ReasoningDelta`s opened.
                self.close_text(out);
                let id = run.new_message_id();
                out.push(event::text_message_start(&id));
                out.push(event::text_message_content(&id, &text));
                out.push(event::text_message_end(&id));
            }
        }
    }

    /// Append `rest` to the message of the last text delta, and open it again if it is
    /// closed. The message is then the parent of the next calls.
    fn continue_message(&mut self, rest: &str, out: &mut Vec<Value>) {
        let id = self.last_text.clone();
        if !(self.open_text == OpenText::Message && self.current_message == id) {
            self.close_text(out);
            out.push(event::text_message_start(&id));
            self.current_message.clone_from(&id);
            self.open_text = OpenText::Message;
        }
        out.push(event::text_message_content(&id, rest));
        self.close_text(out);
        self.parent_message = id;
    }

    /// Ensure a text-like pair of kind `kind` is open, closing any different kind
    /// that is currently open first. A no-op if `kind` is already open.
    fn open_text(&mut self, kind: TextKind, run: &mut RunState, out: &mut Vec<Value>) {
        let target = match kind {
            TextKind::Message => OpenText::Message,
            TextKind::Thinking => OpenText::Thinking,
        };
        if self.open_text == target {
            return;
        }
        self.close_text(out);
        let id = run.new_message_id();
        self.current_message = id.clone();
        match kind {
            TextKind::Message => {
                out.push(event::text_message_start(&id));
                self.parent_message = id;
            }
            // The span and its one message share the id. AG-UI 1.0 permits it: they are
            // separate namespaces.
            TextKind::Thinking => {
                out.push(event::reasoning_start(&id));
                out.push(event::reasoning_message_start(&id));
            }
        }
        self.open_text = target;
    }

    /// Close whichever text-like pair is currently open, if any.
    fn close_text(&mut self, out: &mut Vec<Value>) {
        match self.open_text {
            OpenText::Message => out.push(event::text_message_end(&self.current_message)),
            OpenText::Thinking => {
                out.push(event::reasoning_message_end(&self.current_message));
                out.push(event::reasoning_end(&self.current_message));
            }
            OpenText::None => {}
        }
        self.open_text = OpenText::None;
    }

    /// Close whichever tool call is currently open, if any, and record it as done so
    /// its `ToolCallItem` — which always arrives later — does not render it twice.
    fn close_call(&mut self, out: &mut Vec<Value>) {
        if let Some(id) = self.open_call.take() {
            out.push(event::tool_call_end(&id));
            self.completed_calls.insert(id);
        }
    }

    /// The AG-UI id for a `ToolCallDelta` of provider id `call_id`. Any delta, named
    /// or not, starts a new occurrence when the current one already had its
    /// `ToolCallItem` (the item comes after all deltas of a call), or when `call_id`
    /// has no occurrence yet. A name-carrying delta (`has_name`) also starts one when
    /// the current occurrence already had a name. An unnamed delta before the item
    /// stays on the current occurrence, and a name that arrives on a later delta
    /// attaches to the occurrence that the first delta started. When an unnamed
    /// delta starts a new occurrence that gets an alias (a reused id: the current
    /// occurrence already had its item, or the run used the id before, for example
    /// because an orphan result used it), the new occurrence waits for its name
    /// (`awaiting_name`). `force_new` starts a new occurrence in all cases: a named
    /// delta after held chunks is a new call.
    fn occurrence_for_delta(
        &mut self,
        call_id: &str,
        has_name: bool,
        force_new: bool,
        run: &mut RunState,
    ) -> String {
        if let Some(occ) = self.current.get_mut(call_id) {
            if !(force_new || occ.item_seen || (has_name && occ.named)) {
                occ.named |= has_name;
                return occ.agui_id.clone();
            }
        }
        let agui_id = self.new_occurrence(call_id, run);
        if let Some(occ) = self.current.get_mut(call_id) {
            occ.named = has_name;
        }
        if agui_id != call_id && !has_name {
            self.awaiting_name.insert(agui_id.clone());
        }
        agui_id
    }

    /// The AG-UI id for a `ToolCallItem` of provider id `call_id`. The item starts a
    /// new occurrence when the current one already had its item (a non-streamed call
    /// that reuses the id), or when `call_id` has no occurrence yet.
    fn occurrence_for_item(&mut self, call_id: &str, run: &mut RunState) -> String {
        if let Some(occ) = self.current.get_mut(call_id) {
            if !occ.item_seen {
                occ.item_seen = true;
                return occ.agui_id.clone();
            }
        }
        let agui_id = self.new_occurrence(call_id, run);
        if let Some(occ) = self.current.get_mut(call_id) {
            occ.item_seen = true;
        }
        agui_id
    }

    /// Start a new occurrence of provider id `call_id` and return its AG-UI id:
    /// `call_id` itself when the run has not used it, else `{call_id}-{n}` with the
    /// smallest `n` ≥ 2 that the run has not used.
    fn new_occurrence(&mut self, call_id: &str, run: &mut RunState) -> String {
        if self.current.get(call_id).is_some_and(|occ| !occ.item_seen) {
            self.replaced_ids.insert(call_id.to_owned());
        }
        let agui_id = run.unused_id(call_id);
        run.used_ids.insert(agui_id.clone());
        self.call_parents
            .insert(agui_id.clone(), self.parent_message.clone());
        self.current.insert(
            call_id.to_owned(),
            Occurrence {
                agui_id: agui_id.clone(),
                named: false,
                item_seen: false,
                handoffs_before: self.handoffs_seen,
            },
        );
        agui_id
    }

    /// Feed one args chunk to AG-UI id `call_id`: emit it in the open span, open the
    /// span, or buffer it (see the `ToolCallDelta` arm).
    fn feed_delta(
        &mut self,
        call_id: &str,
        name: Option<&str>,
        args_delta: &str,
        out: &mut Vec<Value>,
    ) {
        if let Some(name) = name {
            self.awaiting_name.remove(call_id);
            self.call_names
                .entry(call_id.to_owned())
                .or_insert_with(|| name.to_owned());
        }
        if self.open_call.as_deref() == Some(call_id) {
            // A continuation of the currently-open call.
            self.send_args(call_id, args_delta, out);
        } else if self.open_call.is_none() && !self.awaiting_name.contains(call_id) {
            // Nothing else is streaming and the call does not wait for its
            // name: open this call now. If chunks for it were buffered while
            // another call held the single active span, or while it waited
            // for its name, replay them first — they were received before this one, and a
            // client concatenating `TOOL_CALL_ARGS` deltas would otherwise
            // rebuild the call's arguments out of order.
            let buffered = self.take_buffered(call_id);
            out.push(event::tool_call_start(
                call_id,
                self.name_of(call_id),
                self.parent_of(call_id),
            ));
            if let Some(buffered) = buffered {
                self.send_args(call_id, &buffered, out);
            }
            self.send_args(call_id, args_delta, out);
            self.open_call = Some(call_id.to_owned());
        } else {
            // A different call is streaming (a branch has only one open
            // span), or this new occurrence of a reused id waits for its
            // name (`TOOL_CALL_START` carries it): buffer this id's content
            // rather than emitting a START now — it is flushed as a complete span once
            // its own `ToolCallItem` arrives, when a later delta resumes it
            // above, or at the latest when the branch ends.
            match self.buffered_calls.iter_mut().find(|(id, _)| id == call_id) {
                Some(entry) => entry.1.push_str(args_delta),
                None => self
                    .buffered_calls
                    .push((call_id.to_owned(), args_delta.to_owned())),
            }
        }
    }

    /// Whether an unnamed delta for provider id `call_id` must be held: its current
    /// occurrence had no item and started before the latest `HandoffItem`.
    fn holds_chunk(&self, call_id: &str) -> bool {
        self.current
            .get(call_id)
            .is_some_and(|occ| !occ.item_seen && occ.handoffs_before < self.handoffs_seen)
    }

    /// Remove and return the chunks held for provider id `call_id`, if any.
    fn take_held(&mut self, call_id: &str) -> Option<String> {
        let pos = self.held_chunks.iter().position(|(id, _)| id == call_id)?;
        Some(self.held_chunks.remove(pos).1)
    }

    /// Give the chunks held for provider id `call_id`, if any, to its current
    /// occurrence.
    fn release_held(&mut self, call_id: &str, out: &mut Vec<Value>) {
        if let Some(held) = self.take_held(call_id) {
            let agui_id = self.agui_id_of(call_id);
            self.feed_delta(&agui_id, None, &held, out);
        }
    }

    /// The AG-UI id of the current occurrence of provider id `call_id`, or `call_id`
    /// itself when it has none (a call that this branch never saw).
    fn agui_id_of(&self, call_id: &str) -> String {
        self.current
            .get(call_id)
            .map_or_else(|| call_id.to_owned(), |occ| occ.agui_id.clone())
    }

    /// Emit `TOOL_CALL_ARGS` for AG-UI id `call_id`, and record the text.
    fn send_args(&mut self, call_id: &str, delta: &str, out: &mut Vec<Value>) {
        out.push(event::tool_call_args(call_id, delta));
        self.sent_args
            .entry(call_id.to_owned())
            .or_default()
            .push_str(delta);
    }

    /// Emit one complete, self-contained span for AG-UI id `call_id`, with one
    /// `TOOL_CALL_ARGS` for each of `args`, and record it as closed.
    fn emit_span(&mut self, call_id: &str, name: &str, args: &[&str], out: &mut Vec<Value>) {
        out.push(event::tool_call_start(
            call_id,
            name,
            self.parent_of(call_id),
        ));
        for delta in args {
            self.send_args(call_id, delta, out);
        }
        out.push(event::tool_call_end(call_id));
        self.completed_calls.insert(call_id.to_owned());
    }

    /// Render the `ToolCallItem` of provider id `provider_id`: end its open span, send
    /// its buffered args, or make the whole call. Also send the args that
    /// no delta carried (see "Partial deltas" in the module docs).
    fn finish_call(
        &mut self,
        provider_id: &str,
        name: &str,
        args: &Value,
        run: &mut RunState,
        out: &mut Vec<Value>,
    ) {
        let call_id = &self.occurrence_for_item(provider_id, run);
        let buffered = self.take_buffered(call_id);
        let may_complete = !self.replaced_ids.contains(provider_id)
            && self
                .call_names
                .get(call_id)
                .is_some_and(|known| known == name);
        let tail = if may_complete {
            let mut sent = self.sent_args.get(call_id).cloned().unwrap_or_default();
            sent.push_str(buffered.as_deref().unwrap_or_default());
            self.completion(call_id, &sent, args, run)
        } else {
            None
        };
        if self.open_call.as_deref() == Some(call_id.as_str()) {
            // The call this item describes is the one currently open.
            if let Some(tail) = tail {
                self.send_args(call_id, &tail, out);
            }
            self.close_call(out);
        } else if self.completed_calls.contains(call_id) {
            // This call's span is already emitted and closed — by its own deltas, or
            // by a foreign event (a `TokenDelta`, another call's item) that had to
            // close it to take the single active span. A second span is only for text
            // that the client does not have: buffered args, or the completion.
            let parts: Vec<&str> = buffered.iter().chain(&tail).map(String::as_str).collect();
            if !parts.is_empty() {
                self.close_call(out);
                self.emit_span(call_id, name, &parts, out);
            }
        } else if let Some(buffered) = buffered {
            // Deltas for this call were buffered while another call was open: flush
            // the whole thing now as one complete, self-contained span. Nothing
            // guarantees `ToolCallItem`s arrive in the order their calls opened, so
            // close whatever is still open first — a complete span emitted inside
            // another one would overlap. Nothing of the call went out, so the args of
            // the item replace cut args. This needs no tail.
            let is_cut = may_complete && !is_complete(&buffered, args);
            let text = if is_cut { args.to_string() } else { buffered };
            self.close_call(out);
            self.emit_span(call_id, name, &[&text], out);
        } else {
            // No deltas were streamed for this call (non-streaming provider):
            // synthesize the whole triple from the item's own args so the client still
            // sees a complete call — again, not nested inside whatever call is
            // currently open.
            self.close_call(out);
            self.emit_span(call_id, name, &[&args.to_string()], out);
        }
        self.sent_args.remove(call_id);
    }

    /// The text that completes `sent` to `args`, or nothing. It writes a debug log when
    /// cut args went out and no text can safely complete them.
    fn completion(
        &self,
        call_id: &str,
        sent: &str,
        args: &Value,
        run: &RunState,
    ) -> Option<String> {
        let tail = json_tail(sent, args);
        if tail.is_none() && self.sent_args.contains_key(call_id) && !is_complete(sent, args) {
            tracing::debug!(
                target: "paigasus::runtime_agentcore::agui",
                thread_id = ?run.thread_id,
                run_id = ?run.run_id,
                tool_call_id = ?call_id,
                "cannot complete the cut arguments of a tool call"
            );
        }
        tail
    }

    /// The tool name recorded for AG-UI id `call_id`, falling back to `"unknown"` only
    /// when no delta for it ever carried one.
    fn name_of(&self, call_id: &str) -> &str {
        self.call_names
            .get(call_id)
            .map_or("unknown", String::as_str)
    }

    /// The parent message recorded for AG-UI id `call_id`, or an empty text.
    fn parent_of(&self, call_id: &str) -> &str {
        self.call_parents.get(call_id).map_or("", String::as_str)
    }

    /// Remove and return the args buffered for AG-UI id `call_id` while a different call
    /// held the active span, if any.
    fn take_buffered(&mut self, call_id: &str) -> Option<String> {
        let pos = self
            .buffered_calls
            .iter()
            .position(|(id, _)| id == call_id)?;
        Some(self.buffered_calls.remove(pos).1)
    }

    /// Close a still-open `STEP_STARTED`, if any.
    fn close_step(&mut self, out: &mut Vec<Value>) {
        if self.step_open {
            out.push(event::step_finished("turn"));
            self.step_open = false;
        }
    }

    /// Close every still-open pair of this branch: text/thinking, held chunks (given to
    /// their current occurrence), the open tool call, every still-buffered tool call
    /// (each as a complete span), then the step. Nothing may be left buffered once a
    /// branch ends.
    fn close(&mut self, out: &mut Vec<Value>) {
        let first = out.len();
        self.close_text(out);
        // Held chunks that no name or item decided belong to the current occurrence.
        for (id, held) in std::mem::take(&mut self.held_chunks) {
            let agui_id = self.agui_id_of(&id);
            self.feed_delta(&agui_id, None, &held, out);
        }
        self.close_call(out);
        for (id, args) in std::mem::take(&mut self.buffered_calls) {
            let name = self.name_of(&id).to_owned();
            self.emit_span(&id, &name, &[&args], out);
        }
        self.close_step(out);
        self.attribute(&mut out[first..]);
    }
}

/// Whether `sent` is a complete argument text. A blank text is complete for a call with
/// no arguments.
fn is_complete(sent: &str, args: &Value) -> bool {
    let no_arguments = args.as_object().is_some_and(Map::is_empty);
    (no_arguments && sent.trim().is_empty()) || serde_json::from_str::<Value>(sent).is_ok()
}

/// Build a `CUSTOM` frame carrying the full serialized event as its `value`.
fn custom(name: &str, ev: &AgentEvent) -> Value {
    event::custom(name, to_value(ev))
}

/// Serialize an event for a `CUSTOM` frame's `value`, degrading to `null` rather than
/// failing — a frame with a null value still tells the client the event happened.
fn to_value(ev: &AgentEvent) -> Value {
    serde_json::to_value(ev).unwrap_or(Value::Null)
}

/// Concatenate the text blocks of a content list, ignoring non-text parts.
fn text_of(content: &[ContentPart]) -> String {
    content
        .iter()
        .filter_map(|c| match c {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use paigasus_helikon_core::{ContentPart, GuardrailKind, Item, TokenUsage};
    use std::collections::BTreeMap;

    /// A mapper whose frames all go through a [`Client`].
    struct Checked {
        mapper: EventMapper,
        client: Client,
        tracker: BranchTracker,
        /// The path and the `subagentRunId` of each running branch invocation. The id is
        /// `None` before the first frame.
        invocations: Vec<(Vec<String>, Owner)>,
        /// Each `subagentRunId` of the run.
        used_tags: HashSet<String>,
    }

    impl Checked {
        fn new(mapper: EventMapper) -> Self {
            Self {
                mapper,
                client: Client::default(),
                tracker: BranchTracker::new(),
                invocations: Vec::new(),
                used_tags: HashSet::new(),
            }
        }

        /// Check the source of the frames of one event that does not end the run. An
        /// event at a path ends the invocations below it, and only they can also send
        /// frames. A new invocation must have a new id.
        fn check_source(&mut self, frames: &[Value]) {
            let path = self.tracker.path();
            let (ended, running) = std::mem::take(&mut self.invocations)
                .into_iter()
                .partition::<Vec<_>, _>(|(other, _)| is_below(other, path));
            self.invocations = running;
            let own = frames
                .iter()
                .map(tag)
                .filter(|tag| tag.is_none() || ended.iter().all(|(_, known)| known != tag));
            if path.is_empty() {
                assert!(own.into_iter().all(|tag| tag.is_none()), "{frames:?}");
                return;
            }
            let known = self.invocations.iter().position(|(other, _)| other == path);
            let at = known.unwrap_or_else(|| {
                self.invocations.push((path.to_vec(), None));
                self.invocations.len() - 1
            });
            let expected = &mut self.invocations[at].1;
            for tag in own {
                if expected.is_none() {
                    let id = tag.clone().expect("a frame of a branch has a tag");
                    assert!(self.used_tags.insert(id), "a second use: {frames:?}");
                    expected.clone_from(&tag);
                }
                assert_eq!(tag, *expected, "{frames:?}");
            }
        }

        fn check(&mut self, frames: Vec<Value>) -> Vec<Value> {
            for frame in &frames {
                self.client.apply(frame);
            }
            frames
        }

        fn push(&mut self, ev: &AgentEvent) -> Vec<Value> {
            let marker = self.tracker.observe(ev);
            let frames = self.mapper.push(ev);
            let terminal = matches!(
                ev,
                AgentEvent::RunCompleted { .. }
                    | AgentEvent::RunStopped { .. }
                    | AgentEvent::RunFailed { .. }
                    | AgentEvent::RunDeferred { .. }
            );
            if !marker && !terminal {
                self.check_source(&frames);
            }
            self.check(frames)
        }

        fn finish(&mut self) -> Vec<Value> {
            let frames = self.mapper.finish();
            self.check(frames)
        }

        fn failed(&mut self, code: &str, message: &str) -> Vec<Value> {
            let frames = self.mapper.failed(code, message);
            self.check(frames)
        }

        fn interrupted(&mut self, interrupts: Vec<Value>) -> Vec<Value> {
            let frames = self.mapper.interrupted(interrupts);
            self.check(frames)
        }

        fn close_all(&mut self, out: &mut Vec<Value>) {
            let mut frames = Vec::new();
            self.mapper.close_all(&mut frames);
            out.extend(self.check(frames));
        }
    }

    fn mapper() -> Checked {
        Checked::new(EventMapper::new(
            "t1".to_owned(),
            "r1".to_owned(),
            None,
            HashSet::new(),
        ))
    }

    /// Collect the `type` of every frame produced for a sequence of events.
    fn types(events: &[AgentEvent]) -> Vec<String> {
        let mut m = mapper();
        let mut out = Vec::new();
        for e in events {
            for f in m.push(e) {
                out.push(f["type"].as_str().unwrap().to_owned());
            }
        }
        // Not `finish`: most of these sequences are a part of a run with no terminal.
        let mut rest = Vec::new();
        m.close_all(&mut rest);
        for f in rest {
            out.push(f["type"].as_str().unwrap().to_owned());
        }
        out
    }

    /// Like [`types`] but keeps the full frame, not just its `type` — for tests that
    /// need other fields (`toolCallId`, `delta`, …).
    fn frames_of(events: &[AgentEvent]) -> Vec<Value> {
        let mut m = mapper();
        let mut out = Vec::new();
        for e in events {
            out.extend(m.push(e));
        }
        // Not `finish`: most of these sequences are a part of a run with no terminal.
        m.close_all(&mut out);
        out
    }

    /// The `type` of every frame, for exact-sequence assertions.
    fn kinds_of(frames: &[Value]) -> Vec<&str> {
        frames.iter().map(|f| f["type"].as_str().unwrap()).collect()
    }

    fn tc_delta(call_id: &str, name: Option<&str>, args_delta: &str) -> AgentEvent {
        AgentEvent::ToolCallDelta {
            call_id: call_id.to_owned(),
            name: name.map(str::to_owned),
            args_delta: args_delta.to_owned(),
        }
    }

    fn tc_item(call_id: &str, name: &str) -> AgentEvent {
        AgentEvent::ToolCallItem {
            item: Item::ToolCall {
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                args: serde_json::json!({}),
            },
        }
    }

    #[test]
    fn provider_data_only_message_emits_no_frames() {
        let provider_data = AgentEvent::MessageOutput {
            item: Item::AssistantMessage {
                content: vec![ContentPart::ProviderData {
                    provider: "gemini".to_owned(),
                    call_id: None,
                    data: serde_json::json!({"thoughtSignature": "SIG_A"}),
                }],
                agent: None,
            },
        };
        let with = frames_of(&[
            tc_delta("c1", Some("lookup"), "{\"q\":"),
            provider_data,
            tc_delta("c1", None, "1}"),
            tc_item("c1", "lookup"),
        ]);
        let without = frames_of(&[
            tc_delta("c1", Some("lookup"), "{\"q\":"),
            tc_delta("c1", None, "1}"),
            tc_item("c1", "lookup"),
        ]);
        assert_eq!(with, without);
    }

    /// Assert that `TOOL_CALL_*` frames in `frames` nest properly: at most one call
    /// open at a time, every `TOOL_CALL_ARGS` carried by the call that is open (so
    /// no id's args can leak outside its own span), every `END` matching whichever
    /// call is open, and nothing left open by the end of the sequence.
    ///
    /// Nesting only — [`assert_tool_calls_well_formed`] is the full invariant and is
    /// what tests should normally use. This weaker form exists for the one ordering
    /// that cannot satisfy the stronger one: a delta revisiting an id whose span a
    /// foreign event already closed can only be rendered as a *second* span for that
    /// id (see `a_delta_revisiting_a_closed_id_keeps_its_args_and_its_name`).
    /// Regression (CodeRabbit, PR #186): a `MessageOutput` synthesizing its own text
    /// triple must not nest that triple inside a still-open tool call. Reachable today
    /// with a `ToolCallDelta` followed by a `MessageOutput` that streamed no deltas.
    #[test]
    fn a_synthesized_message_does_not_nest_inside_an_open_tool_call() {
        let mut m = mapper();
        let mut frames = Vec::new();
        frames.extend(m.push(&AgentEvent::ToolCallDelta {
            call_id: "tc1".to_owned(),
            name: Some("search".to_owned()),
            args_delta: "{}".to_owned(),
        }));
        frames.extend(m.push(&AgentEvent::MessageOutput {
            item: Item::AssistantMessage {
                content: vec![ContentPart::Text {
                    text: "done".to_owned(),
                }],
                agent: None,
            },
        }));
        frames.extend(m.finish());
        assert_tool_call_nesting(&frames);
    }

    /// Regression (CodeRabbit, PR #186): a tool-call span must not cross a
    /// `STEP_FINISHED`/`STEP_STARTED` boundary.
    #[test]
    fn a_tool_call_span_does_not_cross_a_turn_boundary() {
        let mut m = mapper();
        let mut frames = Vec::new();
        frames.extend(m.push(&AgentEvent::TurnStarted { turn: 1 }));
        frames.extend(m.push(&AgentEvent::ToolCallDelta {
            call_id: "tc1".to_owned(),
            name: Some("search".to_owned()),
            args_delta: "{}".to_owned(),
        }));
        frames.extend(m.push(&AgentEvent::TurnStarted { turn: 2 }));
        frames.extend(m.finish());
        assert_tool_call_nesting(&frames);
    }

    fn assert_tool_call_nesting(frames: &[Value]) {
        let mut open: Option<&str> = None;
        for f in frames {
            match f["type"].as_str().unwrap() {
                "TOOL_CALL_START" => {
                    let id = f["toolCallId"].as_str().unwrap();
                    assert!(
                        open.is_none(),
                        "TOOL_CALL_START for {id:?} while {open:?} is still open: {frames:?}"
                    );
                    open = Some(id);
                }
                "TOOL_CALL_ARGS" => {
                    let id = f["toolCallId"].as_str().unwrap();
                    assert_eq!(
                        open,
                        Some(id),
                        "TOOL_CALL_ARGS for {id:?} outside that call's own span \
                         (open: {open:?}): {frames:?}"
                    );
                }
                "TOOL_CALL_END" => {
                    let id = f["toolCallId"].as_str().unwrap();
                    assert_eq!(
                        open,
                        Some(id),
                        "TOOL_CALL_END for {id:?} does not match the open call {open:?}: {frames:?}"
                    );
                    open = None;
                }
                // Nothing else may appear inside a call's span. Checking only the
                // `TOOL_CALL_*` frames would let a text triple or a step boundary nest
                // inside an open call and still pass — which is exactly how two
                // missing `close_call`s once went unnoticed here.
                other => {
                    assert!(
                        open.is_none(),
                        "{other} emitted while tool call {open:?} is still open: {frames:?}"
                    );
                }
            }
        }
        assert!(open.is_none(), "a tool call was left open: {frames:?}");
    }

    /// Assert every tool-call invariant the mapper owes an AG-UI client, for the
    /// `frames` produced by `events`:
    ///
    /// 1. spans nest and never overlap ([`assert_tool_call_nesting`]);
    /// 2. each AG-UI call id opens **at most once** across the whole sequence — a
    ///    nesting check cannot see a duplicate `START`, yet one call split across two
    ///    spans is exactly what breaks a client that keys state on `toolCallId`;
    /// 3. each call occurrence's args are emitted **in receipt order and in full** —
    ///    concatenating the `TOOL_CALL_ARGS` deltas the mapper emitted for an AG-UI id
    ///    must reproduce the concatenation of that occurrence's `ToolCallDelta`
    ///    chunks in the order they arrived. Reordering or dropping a chunk yields
    ///    malformed JSON on the client, and (1) and (2) are both blind to it;
    /// 4. each `TOOL_CALL_RESULT` uses the AG-UI id of the call that its
    ///    `ToolOutputItem` closes.
    ///
    /// A provider id can repeat in one run (Gemini numbers its calls `fc_{n}` per
    /// response). The oracle finds the occurrences from the fixture's own structure,
    /// not from the mapper's rule: it cuts the events at each `TurnStarted`, and each
    /// provider id seen (as a delta or an item) in one cut is one occurrence. A
    /// `HandoffItem` is not a cut: in the fixtures, a handoff child's calls come after
    /// its own `TurnStarted`, and a sibling branch's call can cross a handoff. Occurrence 1 of `x` is `x`, a later one is `x-n` with the
    /// smallest `n` ≥ 2 that no earlier occurrence took. This holds for the
    /// sequential fixtures only: a `ParallelAgent` fixture, where a sibling's
    /// `TurnStarted` cuts one call in two, must use [`assert_tool_call_nesting`].
    ///
    /// Occurrences with no `ToolCallDelta` at all (a non-streaming provider's
    /// `ToolCallItem`) carry no receipt order to check, so (3) skips them.
    fn assert_tool_calls_well_formed(events: &[AgentEvent], frames: &[Value]) {
        assert_tool_call_nesting(frames);

        let mut started: Vec<&str> = Vec::new();
        for f in frames.iter().filter(|f| f["type"] == "TOOL_CALL_START") {
            let id = f["toolCallId"].as_str().unwrap();
            assert!(
                !started.contains(&id),
                "TOOL_CALL_START for {id:?} emitted twice — one call must map to \
                 exactly one span: {frames:?}"
            );
            started.push(id);
        }

        /// The AG-UI id of the occurrence of `call_id` in cut `cut`, allocating it
        /// on the occurrence's first event.
        fn occurrence(
            call_id: &str,
            cut: usize,
            seen: &mut HashMap<(String, usize), String>,
            latest: &mut HashMap<String, String>,
            taken: &mut HashSet<String>,
        ) -> String {
            let key = (call_id.to_owned(), cut);
            if let Some(id) = seen.get(&key) {
                return id.clone();
            }
            let id = if taken.contains(call_id) {
                (2..)
                    .map(|n| format!("{call_id}-{n}"))
                    .find(|alias| !taken.contains(alias))
                    .unwrap()
            } else {
                call_id.to_owned()
            };
            taken.insert(id.clone());
            seen.insert(key, id.clone());
            latest.insert(call_id.to_owned(), id.clone());
            id
        }

        let mut cut = 0usize;
        let mut seen: HashMap<(String, usize), String> = HashMap::new();
        let mut latest: HashMap<String, String> = HashMap::new();
        let mut taken: HashSet<String> = HashSet::new();
        let mut received: BTreeMap<String, String> = BTreeMap::new();
        let mut want_results: Vec<String> = Vec::new();
        for e in events {
            match e {
                AgentEvent::TurnStarted { .. } => cut += 1,
                AgentEvent::ToolCallDelta {
                    call_id,
                    args_delta,
                    ..
                } => {
                    let id = occurrence(call_id, cut, &mut seen, &mut latest, &mut taken);
                    received.entry(id).or_default().push_str(args_delta);
                }
                AgentEvent::ToolCallItem {
                    item: Item::ToolCall { call_id, .. },
                } => {
                    occurrence(call_id, cut, &mut seen, &mut latest, &mut taken);
                }
                AgentEvent::ToolOutputItem {
                    item: Item::ToolResult { call_id, .. },
                } => {
                    // A result with no occurrence uses the provider id, or the next
                    // free `{id}-{n}` when that id is already taken, and the mapper
                    // counts the id as used, as the oracle does here.
                    let id = latest.get(call_id).cloned().unwrap_or_else(|| {
                        let id = if taken.contains(call_id) {
                            (2..)
                                .map(|n| format!("{call_id}-{n}"))
                                .find(|alias| !taken.contains(alias))
                                .unwrap()
                        } else {
                            call_id.clone()
                        };
                        taken.insert(id.clone());
                        id
                    });
                    want_results.push(id);
                }
                _ => {}
            }
        }
        let mut emitted: BTreeMap<&str, String> = BTreeMap::new();
        for f in frames.iter().filter(|f| f["type"] == "TOOL_CALL_ARGS") {
            emitted
                .entry(f["toolCallId"].as_str().unwrap())
                .or_default()
                .push_str(f["delta"].as_str().unwrap());
        }
        for (id, want) in &received {
            let got = emitted.get(id.as_str()).map_or("", String::as_str);
            assert_eq!(
                got, want,
                "args for {id:?} must be emitted in receipt order and in full: {frames:?}"
            );
        }
        let got_results: Vec<&str> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_RESULT")
            .map(|f| f["toolCallId"].as_str().unwrap())
            .collect();
        assert_eq!(
            got_results, want_results,
            "each TOOL_CALL_RESULT must use the AG-UI id of the call it closes: {frames:?}"
        );
    }

    fn assistant(text: &str) -> Item {
        Item::AssistantMessage {
            content: vec![ContentPart::Text {
                text: text.to_owned(),
            }],
            agent: None,
        }
    }

    #[test]
    fn run_lifecycle_maps_to_run_started_and_finished() {
        let t = types(&[
            AgentEvent::RunStarted {
                agent: "a".to_owned(),
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ]);
        assert_eq!(t, vec!["RUN_STARTED", "RUN_FINISHED"]);
    }

    #[test]
    fn user_message_injected_maps_to_a_custom_frame() {
        let mut m = mapper();
        let frames = m.push(&AgentEvent::UserMessageInjected {
            content: vec![ContentPart::Text {
                text: "hi".to_owned(),
            }],
        });
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["type"], "CUSTOM");
        assert_eq!(frames[0]["name"], "helikon.user_message_injected");
    }

    #[test]
    fn run_stopped_maps_to_a_custom_frame_then_run_finished() {
        let t = types(&[
            AgentEvent::RunStarted {
                agent: "a".to_owned(),
            },
            AgentEvent::RunStopped {
                reason: "enough".to_owned(),
                usage: TokenUsage::default(),
            },
        ]);
        assert_eq!(t, vec!["RUN_STARTED", "CUSTOM", "RUN_FINISHED"]);
        let mut m = mapper();
        let frames = m.push(&AgentEvent::RunStopped {
            reason: "enough".to_owned(),
            usage: TokenUsage::default(),
        });
        assert_eq!(frames[0]["name"], "helikon.run_stopped");
        assert_eq!(frames[0]["value"]["reason"], "enough");
    }

    #[test]
    fn token_deltas_are_bracketed_exactly_once() {
        let t = types(&[
            AgentEvent::RunStarted {
                agent: "a".to_owned(),
            },
            AgentEvent::TokenDelta {
                text: "he".to_owned(),
            },
            AgentEvent::TokenDelta {
                text: "llo".to_owned(),
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ]);
        assert_eq!(
            t,
            vec![
                "RUN_STARTED",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "RUN_FINISHED",
            ]
        );
    }

    /// Regression for the ordering bug: `TOOL_CALL_START` must precede every
    /// `TOOL_CALL_ARGS` for the same id, even though `ToolCallItem` arrives *after* the
    /// deltas in the real core event order.
    #[test]
    fn tool_call_start_precedes_args_despite_item_arriving_last() {
        let t = types(&[
            AgentEvent::ToolCallDelta {
                call_id: "tc1".to_owned(),
                name: Some("search".to_owned()),
                args_delta: "{\"q\":".to_owned(),
            },
            AgentEvent::ToolCallDelta {
                call_id: "tc1".to_owned(),
                name: None,
                args_delta: "\"x\"}".to_owned(),
            },
            AgentEvent::ToolCallItem {
                item: Item::ToolCall {
                    call_id: "tc1".to_owned(),
                    name: "search".to_owned(),
                    args: serde_json::json!({"q": "x"}),
                },
            },
        ]);
        assert_eq!(
            t,
            vec![
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
            ]
        );
        let start = t.iter().position(|x| x == "TOOL_CALL_START").unwrap();
        let first_args = t.iter().position(|x| x == "TOOL_CALL_ARGS").unwrap();
        assert!(start < first_args, "START must precede ARGS");
    }

    /// A non-streaming provider emits no deltas at all: `ToolCallItem` must then
    /// synthesize the whole triple rather than emit a bare, unmatched END.
    #[test]
    fn tool_call_item_without_deltas_synthesizes_the_full_triple() {
        let t = types(&[AgentEvent::ToolCallItem {
            item: Item::ToolCall {
                call_id: "tc9".to_owned(),
                name: "lookup".to_owned(),
                args: serde_json::json!({"a": 1}),
            },
        }]);
        assert_eq!(
            t,
            vec!["TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_END"]
        );
    }

    /// Regression: an agent that emits only `MessageOutput` (non-streaming providers,
    /// workflow agents, the crate's own test fixtures) must still produce *visible*
    /// text. Asserting balance alone would pass on an empty stream.
    #[test]
    fn message_output_without_deltas_produces_visible_text() {
        let mut m = mapper();
        let frames = m.push(&AgentEvent::MessageOutput {
            item: assistant("the whole answer"),
        });
        let kinds: Vec<&str> = frames.iter().map(|f| f["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            vec![
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END"
            ]
        );
        assert_eq!(frames[1]["delta"], "the whole answer");
    }

    /// When deltas already streamed the text, `MessageOutput` only closes the run — it
    /// must not repeat the text.
    #[test]
    fn message_output_after_deltas_only_closes_the_run() {
        let mut m = mapper();
        let _ = m.push(&AgentEvent::TokenDelta {
            text: "streamed".to_owned(),
        });
        let frames = m.push(&AgentEvent::MessageOutput {
            item: assistant("streamed"),
        });
        let kinds: Vec<&str> = frames.iter().map(|f| f["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, vec!["TEXT_MESSAGE_END"]);
    }

    /// Regression: `STEP_STARTED` is a paired event with no "turn finished" source
    /// event, so the mapper must close it on the next turn and on the terminal.
    #[test]
    fn steps_are_balanced_across_turns() {
        let t = types(&[
            AgentEvent::TurnStarted { turn: 0 },
            AgentEvent::TurnStarted { turn: 1 },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ]);
        assert_eq!(
            t,
            vec![
                "STEP_STARTED",
                "STEP_FINISHED",
                "STEP_STARTED",
                "STEP_FINISHED",
                "RUN_FINISHED",
            ]
        );
    }

    /// `ModelUsage` has no AG-UI frame. It must not reach the `helikon.unknown` fallback.
    #[test]
    fn model_usage_maps_to_no_frame() {
        let mut m = mapper();
        let frames = m.push(&AgentEvent::ModelUsage {
            usage: TokenUsage::default(),
        });
        assert!(frames.is_empty(), "got frames: {frames:?}");
    }

    /// Every opened pair must close even when the run fails mid-text.
    #[test]
    fn run_failed_mid_text_closes_every_open_pair() {
        let t = types(&[
            AgentEvent::TurnStarted { turn: 0 },
            AgentEvent::TokenDelta {
                text: "partial".to_owned(),
            },
            AgentEvent::ReasoningDelta {
                text: "hmm".to_owned(),
            },
            AgentEvent::RunFailed {
                error: "boom".to_owned(),
            },
        ]);
        assert_eq!(
            t,
            vec![
                "STEP_STARTED",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "REASONING_START",
                "REASONING_MESSAGE_START",
                "REASONING_MESSAGE_CONTENT",
                "REASONING_MESSAGE_END",
                "REASONING_END",
                "STEP_FINISHED",
                "RUN_ERROR",
            ]
        );
    }

    #[test]
    fn interleaved_text_and_reasoning_never_overlap() {
        let t = types(&[
            AgentEvent::TokenDelta {
                text: "a".to_owned(),
            },
            AgentEvent::ReasoningDelta {
                text: "b".to_owned(),
            },
            AgentEvent::TokenDelta {
                text: "c".to_owned(),
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ]);
        assert_eq!(
            t,
            vec![
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "REASONING_START",
                "REASONING_MESSAGE_START",
                "REASONING_MESSAGE_CONTENT",
                "REASONING_MESSAGE_END",
                "REASONING_END",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "RUN_FINISHED",
            ]
        );
    }

    #[test]
    fn tool_output_maps_to_tool_call_result() {
        let t = types(&[AgentEvent::ToolOutputItem {
            item: Item::ToolResult {
                call_id: "tc1".to_owned(),
                content: vec![ContentPart::Text {
                    text: "done".to_owned(),
                }],
            },
        }]);
        assert_eq!(t, vec!["TOOL_CALL_RESULT"]);
    }

    #[test]
    fn helikon_specific_events_become_namespaced_custom_events() {
        let cases: Vec<(AgentEvent, &str)> = vec![
            (
                AgentEvent::GuardrailTriggered {
                    kind: GuardrailKind::InputPolicy,
                    info: serde_json::json!({}),
                },
                "helikon.guardrail",
            ),
            (
                AgentEvent::ApprovalRequested {
                    call_id: "c".to_owned(),
                    tool: "t".to_owned(),
                    args: serde_json::json!({}),
                },
                "helikon.approval",
            ),
            (
                AgentEvent::PermissionDenied {
                    tool: "t".to_owned(),
                    reason: "nope".to_owned(),
                },
                "helikon.permission_denied",
            ),
            (
                AgentEvent::HandoffItem {
                    from: "a".to_owned(),
                    to: "b".to_owned(),
                },
                "helikon.handoff",
            ),
            (
                AgentEvent::AgentUpdated {
                    agent: "b".to_owned(),
                },
                "helikon.agent_updated",
            ),
            (AgentEvent::RepairStarted { attempt: 1 }, "helikon.repair"),
            (
                AgentEvent::StructuredOutputFailed {
                    schema_errors: vec!["e".to_owned()],
                    final_text: "x".to_owned(),
                },
                "helikon.structured_output_failed",
            ),
        ];
        for (event, expected_name) in cases {
            let mut m = mapper();
            let frames = m.push(&event);
            assert_eq!(frames.len(), 1, "expected one frame for {expected_name}");
            assert_eq!(frames[0]["type"], "CUSTOM");
            assert_eq!(frames[0]["name"], expected_name);
            assert!(
                frames[0]["value"].is_object(),
                "the original event JSON must be carried"
            );
        }
    }

    /// `AgentEvent` is `#[non_exhaustive]`, so the mapper's `match` needs a wildcard.
    /// This asserts every variant maps to at least one frame, making the count visible
    /// in review even though the compiler cannot enforce exhaustiveness.
    #[test]
    fn every_known_variant_maps_to_at_least_one_frame() {
        let all: Vec<AgentEvent> = vec![
            AgentEvent::RunStarted {
                agent: "a".to_owned(),
            },
            AgentEvent::TurnStarted { turn: 0 },
            AgentEvent::TokenDelta {
                text: "t".to_owned(),
            },
            AgentEvent::ReasoningDelta {
                text: "r".to_owned(),
            },
            AgentEvent::ToolCallDelta {
                call_id: "c".to_owned(),
                name: Some("n".to_owned()),
                args_delta: "{}".to_owned(),
            },
            AgentEvent::MessageOutput {
                item: assistant("m"),
            },
            AgentEvent::ToolCallItem {
                item: Item::ToolCall {
                    call_id: "c2".to_owned(),
                    name: "n".to_owned(),
                    args: serde_json::json!({}),
                },
            },
            AgentEvent::ToolOutputItem {
                item: Item::ToolResult {
                    call_id: "c2".to_owned(),
                    content: vec![ContentPart::Text {
                        text: "o".to_owned(),
                    }],
                },
            },
            AgentEvent::HandoffItem {
                from: "a".to_owned(),
                to: "b".to_owned(),
            },
            AgentEvent::AgentUpdated {
                agent: "b".to_owned(),
            },
            AgentEvent::GuardrailTriggered {
                kind: GuardrailKind::InputPolicy,
                info: serde_json::json!({}),
            },
            AgentEvent::ApprovalRequested {
                call_id: "c".to_owned(),
                tool: "t".to_owned(),
                args: serde_json::json!({}),
            },
            AgentEvent::PermissionDenied {
                tool: "t".to_owned(),
                reason: "r".to_owned(),
            },
            AgentEvent::RepairStarted { attempt: 1 },
            AgentEvent::StructuredOutputFailed {
                schema_errors: vec![],
                final_text: String::new(),
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
            AgentEvent::RunFailed {
                error: "e".to_owned(),
            },
        ];
        assert_eq!(
            all.len(),
            17,
            "AgentEvent gained or lost a variant — update the mapper"
        );
        for event in &all {
            let mut m = mapper();
            assert!(
                !m.push(event).is_empty(),
                "no frame produced for {event:?} — the wildcard arm must not drop events"
            );
        }
    }

    /// Regression (review round 1, Important 1): a turn that narrates before calling a
    /// tool streams `TokenDelta`s, then a `ToolCallDelta` closes the text block, then
    /// `MessageOutput` + `ToolCallItem` both arrive from `transition()`. The mapper must
    /// recognize the text was already streamed and not re-synthesize it.
    #[test]
    fn message_output_after_deltas_with_an_intervening_tool_call_is_not_repeated() {
        let t = types(&[
            AgentEvent::TokenDelta {
                text: "narrating".to_owned(),
            },
            AgentEvent::ToolCallDelta {
                call_id: "tc1".to_owned(),
                name: Some("search".to_owned()),
                args_delta: "{}".to_owned(),
            },
            AgentEvent::MessageOutput {
                item: assistant("narrating"),
            },
            AgentEvent::ToolCallItem {
                item: Item::ToolCall {
                    call_id: "tc1".to_owned(),
                    name: "search".to_owned(),
                    args: serde_json::json!({}),
                },
            },
        ]);
        let content_count = t.iter().filter(|k| *k == "TEXT_MESSAGE_CONTENT").count();
        assert_eq!(
            content_count, 1,
            "assistant text must not be emitted twice: {t:?}"
        );
    }

    /// Regression (review round 1, Important 2): a tool call whose deltas streamed but
    /// whose `ToolCallItem` never arrives (the run fails first) must still have its
    /// `TOOL_CALL_START` closed — the mapper's own closing-invariant applies to tool
    /// calls exactly as it does to text/thinking/step.
    #[test]
    fn run_failed_closes_an_open_tool_call() {
        let t = types(&[
            AgentEvent::ToolCallDelta {
                call_id: "tc1".to_owned(),
                name: Some("search".to_owned()),
                args_delta: "{}".to_owned(),
            },
            AgentEvent::RunFailed {
                error: "boom".to_owned(),
            },
        ]);
        assert_eq!(
            t,
            vec![
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "RUN_ERROR"
            ]
        );
    }

    /// Regression (review round 1, Important 4): two tool calls whose deltas and items
    /// interleave must never have overlapping START/END spans, because the mapper keeps
    /// one open span in a branch.
    #[test]
    fn parallel_tool_calls_do_not_overlap() {
        let t = types(&[
            AgentEvent::ToolCallDelta {
                call_id: "tc1".to_owned(),
                name: Some("a".to_owned()),
                args_delta: "{".to_owned(),
            },
            AgentEvent::ToolCallDelta {
                call_id: "tc2".to_owned(),
                name: Some("b".to_owned()),
                args_delta: "{".to_owned(),
            },
            AgentEvent::ToolCallItem {
                item: Item::ToolCall {
                    call_id: "tc1".to_owned(),
                    name: "a".to_owned(),
                    args: serde_json::json!({}),
                },
            },
            AgentEvent::ToolCallItem {
                item: Item::ToolCall {
                    call_id: "tc2".to_owned(),
                    name: "b".to_owned(),
                    args: serde_json::json!({}),
                },
            },
        ]);
        assert_eq!(
            t,
            vec![
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                // The item completes the cut args of the open call.
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
            ],
            "no overlap: the first call's END must land before the second call's START: {t:?}"
        );
        let first_end = t.iter().position(|x| x == "TOOL_CALL_END").unwrap();
        let second_start = t.iter().rposition(|x| x == "TOOL_CALL_START").unwrap();
        assert!(first_end < second_start, "spans overlap: {t:?}");
    }

    /// Regression (review round 1, Important 3): `ContentPart::ToolUse` is a supported,
    /// text-free `AssistantMessage` shape (Anthropic-style tool_use blocks). Synthesizing
    /// a triple for it would burn a message id and render a blank bubble with an empty
    /// `delta`, which AG-UI's `TEXT_MESSAGE_CONTENT` schema forbids.
    #[test]
    fn message_output_with_only_non_text_content_does_not_synthesize_a_blank_bubble() {
        let mut m = mapper();
        let frames = m.push(&AgentEvent::MessageOutput {
            item: Item::AssistantMessage {
                content: vec![ContentPart::ToolUse {
                    call_id: "tc1".to_owned(),
                    name: "search".to_owned(),
                    args: serde_json::json!({}),
                }],
                agent: None,
            },
        });
        assert!(
            frames.is_empty(),
            "no TEXT_MESSAGE_* frames for text-free content: {frames:?}"
        );
    }

    /// Regression (review round 1, Important 3): an empty `TokenDelta` must not emit an
    /// empty `TEXT_MESSAGE_CONTENT` frame — AG-UI's schema constrains `delta` to be
    /// non-empty.
    #[test]
    fn empty_token_delta_does_not_emit_an_empty_content_frame() {
        let t = types(&[AgentEvent::TokenDelta {
            text: String::new(),
        }]);
        assert!(
            !t.iter().any(|k| k == "TEXT_MESSAGE_CONTENT"),
            "empty delta must not produce a CONTENT frame: {t:?}"
        );
    }

    /// Regression (review round 2, controller-escalated Important): an empty
    /// `TokenDelta` must not mark the turn as "already streamed" — doing so suppresses
    /// `MessageOutput`'s synthesis branch and the entire assistant message vanishes.
    #[test]
    fn empty_token_delta_does_not_suppress_message_output_synthesis() {
        let mut m = mapper();
        let mut frames = Vec::new();
        frames.extend(m.push(&AgentEvent::TokenDelta {
            text: String::new(),
        }));
        frames.extend(m.push(&AgentEvent::MessageOutput {
            item: assistant("real text"),
        }));
        frames.extend(m.push(&AgentEvent::RunCompleted {
            usage: TokenUsage::default(),
        }));
        let content_frames: Vec<&Value> = frames
            .iter()
            .filter(|f| f["type"] == "TEXT_MESSAGE_CONTENT")
            .collect();
        assert_eq!(
            content_frames.len(),
            1,
            "assistant text must not be dropped: {frames:?}"
        );
        assert_eq!(content_frames[0]["delta"], "real text");
    }

    /// Regression (review round 3, replaces round 2's Minor fix): round 2's "close
    /// and resume" fix re-opened an already-closed id with a bogus `"unknown"` name
    /// and, worse, could later orphan its `TOOL_CALL_END` (round 3's own Important
    /// finding). Round 3 replaces closing-and-resuming with buffering: a delta for a
    /// different id while one call is open is buffered rather than interleaved, so
    /// `delta(a) delta(b) delta(a)` streams only `a` — `b`'s chunk sits buffered
    /// until its own `ToolCallItem` or the run's terminal flushes it.
    #[test]
    fn a_delta_for_a_different_id_is_buffered_not_interleaved() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_delta("b", Some("second"), "2"),
            tc_delta("a", None, "3"),
        ];
        let frames = frames_of(&events);
        // `finish()` (via `frames_of`) drains the still-buffered "b" at the end, so
        // check only the frames up to that drain for the "streaming" assertion.
        let kinds: Vec<&str> = frames.iter().map(|f| f["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds[..3],
            ["TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_ARGS"],
            "only a streams; b is buffered, not interleaved: {frames:?}"
        );
        let start_ids: Vec<&str> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_START")
            .map(|f| f["toolCallId"].as_str().unwrap())
            .collect();
        assert_eq!(
            start_ids,
            vec!["a", "b"],
            "each id must be started exactly once overall (a while streaming, b when \
             flushed at the terminal): {frames:?}"
        );
        let a_args: Vec<&str> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_ARGS" && f["toolCallId"] == "a")
            .map(|f| f["delta"].as_str().unwrap())
            .collect();
        assert_eq!(a_args, vec!["1", "3"], "a's own args, in order: {frames:?}");
        assert_tool_calls_well_formed(&events, &frames);
    }

    /// Regression (review round 3, Important — controller-escalated): round 2's
    /// "close and resume" design could emit a `TOOL_CALL_END` with no matching open
    /// `TOOL_CALL_START` once an id was revisited after closing, silently losing the
    /// args chunk that triggered it. Buffering must never orphan an `END` or drop a
    /// chunk, however text/tool-call events interleave.
    #[test]
    fn interleaved_deltas_then_a_token_delta_never_orphan_a_tool_call_end() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_delta("b", Some("second"), "2"),
            tc_delta("a", None, "3"),
            AgentEvent::TokenDelta {
                text: "hi".to_owned(),
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        let a_start = frames
            .iter()
            .position(|f| f["type"] == "TOOL_CALL_START" && f["toolCallId"] == "a")
            .unwrap();
        let a_end = frames
            .iter()
            .position(|f| f["type"] == "TOOL_CALL_END" && f["toolCallId"] == "a")
            .unwrap();
        let a_args: Vec<&str> = frames
            .iter()
            .enumerate()
            .filter(|(i, f)| {
                *i > a_start
                    && *i < a_end
                    && f["type"] == "TOOL_CALL_ARGS"
                    && f["toolCallId"] == "a"
            })
            .map(|(_, f)| f["delta"].as_str().unwrap())
            .collect();
        assert_eq!(
            a_args,
            vec!["1", "3"],
            "both of a's chunks must land inside its own span: {frames:?}"
        );
    }

    /// Regression (review round 3): a call buffered while another streamed, with no
    /// `ToolCallItem` of its own before the run ends, must be flushed as a complete
    /// span before the terminal frame — never silently dropped.
    #[test]
    fn a_buffered_call_is_flushed_as_a_complete_span_before_the_run_finishes() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_delta("b", Some("second"), "2"),
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        let kinds = kinds_of(&frames);
        let finished_at = kinds.iter().position(|k| *k == "RUN_FINISHED").unwrap();
        assert!(
            kinds[..finished_at].contains(&"TOOL_CALL_END")
                && kinds[..finished_at]
                    .iter()
                    .filter(|k| **k == "TOOL_CALL_END")
                    .count()
                    == 2,
            "both a and b must be fully closed before RUN_FINISHED: {frames:?}"
        );
        let b_frames: Vec<&Value> = frames
            .iter()
            .filter(|f| f.get("toolCallId") == Some(&Value::String("b".to_owned())))
            .collect();
        assert_eq!(
            b_frames
                .iter()
                .map(|f| f["type"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_END"],
            "b flushed as one complete, self-contained span: {frames:?}"
        );
    }

    /// Regression (review round 3): a cheap general invariant check across several
    /// representative tool-call orderings — sequential, interleaved-then-both-items,
    /// buffered-until-terminal, and non-streaming — `TOOL_CALL_START`/`TOOL_CALL_END`
    /// must always form a properly nested, non-overlapping sequence.
    #[test]
    fn tool_call_spans_are_always_well_formed() {
        let scenarios: Vec<Vec<AgentEvent>> = vec![
            vec![tc_delta("x", Some("n"), "1"), tc_item("x", "n")],
            vec![
                tc_delta("a", Some("a"), "1"),
                tc_delta("b", Some("b"), "2"),
                tc_item("a", "a"),
                tc_item("b", "b"),
            ],
            vec![
                tc_delta("a", Some("a"), "1"),
                tc_delta("b", Some("b"), "2"),
                AgentEvent::RunCompleted {
                    usage: TokenUsage::default(),
                },
            ],
            vec![tc_item("z", "z")],
            // A revisited id, terminated via its own item rather than a terminal
            // event — the scenario round 2's "close and resume" design fails on.
            vec![
                tc_delta("a", Some("a"), "1"),
                tc_delta("b", Some("b"), "2"),
                tc_delta("a", None, "3"),
                tc_item("a", "a"),
                tc_item("b", "b"),
            ],
            // Items arriving in an order core does not currently produce (`b`'s
            // before `a`'s, and an item for a call that never streamed) — nothing
            // documents that ordering as a guarantee, so the mapper must hold.
            vec![
                tc_delta("a", Some("a"), "1"),
                tc_delta("b", Some("b"), "2"),
                tc_item("b", "b"),
                tc_item("a", "a"),
            ],
            vec![
                tc_delta("a", Some("a"), "1"),
                tc_item("z", "z"),
                tc_item("a", "a"),
            ],
            // A tool call whose span a foreign event closes, then its own item.
            vec![
                tc_delta("a", Some("a"), "1"),
                AgentEvent::TokenDelta {
                    text: "hi".to_owned(),
                },
                tc_item("a", "a"),
                AgentEvent::RunCompleted {
                    usage: TokenUsage::default(),
                },
            ],
        ];
        for events in scenarios {
            let frames = frames_of(&events);
            assert_tool_calls_well_formed(&events, &frames);
        }
    }

    /// Regression (review round 2, Minor): the single-active-span invariant that
    /// applies to a second tool call's START must also apply to a foreign event type —
    /// a `TokenDelta` (or `ReasoningDelta`/`ToolOutputItem`) arriving while a tool call
    /// is open must close that call first.
    #[test]
    fn a_token_delta_closes_any_open_tool_call_first() {
        let t = types(&[
            AgentEvent::ToolCallDelta {
                call_id: "tc1".to_owned(),
                name: Some("search".to_owned()),
                args_delta: "{}".to_owned(),
            },
            AgentEvent::TokenDelta {
                text: "x".to_owned(),
            },
        ]);
        let end = t
            .iter()
            .position(|k| k == "TOOL_CALL_END")
            .expect("the open tool call must close");
        let start = t
            .iter()
            .position(|k| k == "TEXT_MESSAGE_START")
            .expect("text must open");
        assert!(
            end < start,
            "TOOL_CALL_END must precede TEXT_MESSAGE_START: {t:?}"
        );
    }

    /// Regression (review round 4, Important 1): a `ToolCallItem` whose call was
    /// already closed — here by the `TokenDelta` that interrupted it — must emit
    /// nothing. Round 2 had a guard for this; round 3 dropped it with no
    /// replacement, so the item's arm fell through to the "no deltas were streamed"
    /// synthesis branch and re-emitted a second, complete span for the same id.
    /// Reachable with a single tool call plus one token delta.
    #[test]
    fn an_item_for_an_already_closed_call_does_not_re_emit_its_span() {
        let events = vec![
            tc_delta("a", Some("search"), "{}"),
            AgentEvent::TokenDelta {
                text: "hi".to_owned(),
            },
            tc_item("a", "search"),
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            kinds_of(&frames),
            vec![
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "RUN_FINISHED",
            ],
            "the item's call is already closed — it must add no frames: {frames:?}"
        );
    }

    /// Regression (review round 4, Important 2): when the call that was streaming
    /// closes and a *buffered* id's next delta arrives, the mapper must resume that
    /// id's buffer rather than open a fresh span for it — otherwise the id gets two
    /// `TOOL_CALL_START`s (the first carrying `"unknown"`, since a continuation
    /// delta has no `name`) and its args are emitted out of receipt order, which
    /// concatenates to malformed JSON on the client.
    #[test]
    fn a_delta_resuming_a_buffered_call_does_not_open_a_second_span() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_delta("b", Some("second"), "2"),
            AgentEvent::TokenDelta {
                text: "hi".to_owned(),
            },
            tc_delta("b", None, "3"),
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            kinds_of(&frames),
            vec![
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "RUN_FINISHED",
            ],
            "b's buffered chunk and its resumed chunk belong to one span: {frames:?}"
        );
        let b_start = frames
            .iter()
            .find(|f| f["type"] == "TOOL_CALL_START" && f["toolCallId"] == "b")
            .unwrap();
        assert_eq!(
            b_start["toolCallName"], "second",
            "the resumed span keeps the name from b's first delta: {frames:?}"
        );
    }

    /// Regression (review round 4, Minor 3a): `ToolCallItem`s need not arrive in the
    /// order their calls opened. An item flushing a *buffered* call while a
    /// different call is still streaming must close that call first — round 3
    /// dropped the `close_call` from this branch, nesting the flushed span inside
    /// the open one.
    #[test]
    fn an_item_for_a_buffered_call_closes_the_open_call_first() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_delta("b", Some("second"), "2"),
            tc_item("b", "second"),
            tc_item("a", "first"),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            kinds_of(&frames),
            vec![
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
            ],
            "a closes before b's flushed span opens: {frames:?}"
        );
    }

    /// Regression (review round 4, Minor 3b): the same omission in the other
    /// non-open branch — an item for a call that never streamed any delta
    /// synthesizes a whole span, which must not nest inside a call that is open.
    #[test]
    fn an_item_for_a_call_with_no_deltas_closes_the_open_call_first() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_item("z", "other"),
            tc_item("a", "first"),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            kinds_of(&frames),
            vec![
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
            ],
            "a closes before z's synthesized span opens: {frames:?}"
        );
    }

    /// Regression (review round 4, Minor 4): only a call's *first* delta carries its
    /// `name`, and that delta may be the one that gets buffered with `name: None`
    /// if the name arrives on a later chunk. The mapper must remember the name per
    /// call id, or a buffered span flushed at the terminal renders as `"unknown"`.
    #[test]
    fn a_buffered_calls_name_is_recorded_from_whichever_delta_carries_it() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_delta("b", None, "2"),
            tc_delta("b", Some("second"), "3"),
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        let b_start = frames
            .iter()
            .find(|f| f["type"] == "TOOL_CALL_START" && f["toolCallId"] == "b")
            .unwrap();
        assert_eq!(
            b_start["toolCallName"], "second",
            "the name from b's later delta must reach its flushed span: {frames:?}"
        );
    }

    /// Regression (review round 4, Minor 4): when a buffered call is flushed by its
    /// own `ToolCallItem`, that item carries the authoritative tool name — falling
    /// back to `"unknown"` throws it away.
    #[test]
    fn a_buffered_call_flushed_by_its_item_uses_the_items_name() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_delta("b", None, "2"),
            tc_item("b", "lookup"),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        let b_start = frames
            .iter()
            .find(|f| f["type"] == "TOOL_CALL_START" && f["toolCallId"] == "b")
            .unwrap();
        assert_eq!(
            b_start["toolCallName"], "lookup",
            "the item's own name is authoritative: {frames:?}"
        );
    }

    /// Documents the one ordering that *cannot* satisfy one-span-per-id: a delta
    /// revisiting an id whose span a foreign event (here a `TokenDelta`) already
    /// closed. An `END` is not retractable, so the choice is a second span for that
    /// id or a dropped args chunk — and dropping content is strictly worse. What the
    /// mapper still owes is asserted here: proper nesting, no lost or reordered
    /// args, and the real tool name on *both* spans (a client keyed on
    /// `toolCallId` concatenates them back into one correct call).
    #[test]
    fn a_delta_revisiting_a_closed_id_keeps_its_args_and_its_name() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            AgentEvent::TokenDelta {
                text: "hi".to_owned(),
            },
            tc_delta("a", None, "3"),
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ];
        let frames = frames_of(&events);
        assert_tool_call_nesting(&frames);
        let a_args: String = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_ARGS" && f["toolCallId"] == "a")
            .map(|f| f["delta"].as_str().unwrap())
            .collect();
        assert_eq!(a_args, "13", "no args chunk may be dropped: {frames:?}");
        let names: Vec<&str> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_START")
            .map(|f| f["toolCallName"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec!["first", "first"],
            "a continuation delta has no name of its own — the id's recorded name \
             must be reused rather than falling back to \"unknown\": {frames:?}"
        );
    }

    fn tc_result(call_id: &str, text: &str) -> AgentEvent {
        AgentEvent::ToolOutputItem {
            item: Item::ToolResult {
                call_id: call_id.to_owned(),
                content: vec![ContentPart::Text {
                    text: text.to_owned(),
                }],
            },
        }
    }

    fn turn(n: u32) -> AgentEvent {
        AgentEvent::TurnStarted { turn: n }
    }

    fn completed() -> AgentEvent {
        AgentEvent::RunCompleted {
            usage: TokenUsage::default(),
        }
    }

    /// `(toolCallId, toolCallName)` of every `TOOL_CALL_START`, in frame order.
    fn starts(frames: &[Value]) -> Vec<(String, String)> {
        frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_START")
            .map(|f| {
                (
                    f["toolCallId"].as_str().unwrap().to_owned(),
                    f["toolCallName"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    /// The `toolCallId` of every `TOOL_CALL_RESULT`, in frame order.
    fn result_ids(frames: &[Value]) -> Vec<&str> {
        frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_RESULT")
            .map(|f| f["toolCallId"].as_str().unwrap())
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(id, name)| ((*id).to_owned(), (*name).to_owned()))
            .collect()
    }

    /// SMA-810 (T14): Gemini numbers its calls `fc_{n}` per response, so turn 2 can
    /// reuse turn 1's id for a different call. The reuse must get its own AG-UI id,
    /// its own name and its own complete span, and its result must use that id.
    #[test]
    fn a_reused_call_id_in_a_later_turn_gets_its_own_span() {
        let streamed = vec![
            turn(1),
            tc_delta("fc_0", Some("a"), "{\"x\":1}"),
            tc_item("fc_0", "a"),
            tc_result("fc_0", "ra"),
            turn(2),
            tc_delta("fc_0", Some("b"), "{\"y\":2}"),
            tc_item("fc_0", "b"),
            tc_result("fc_0", "rb"),
            completed(),
        ];
        let not_streamed = vec![
            turn(1),
            tc_item("fc_0", "a"),
            tc_result("fc_0", "ra"),
            turn(2),
            tc_item("fc_0", "b"),
            tc_result("fc_0", "rb"),
            completed(),
        ];
        for events in [streamed, not_streamed] {
            let frames = frames_of(&events);
            assert_tool_calls_well_formed(&events, &frames);
            assert_eq!(
                starts(&frames),
                pairs(&[("fc_0", "a"), ("fc_0-2", "b")]),
                "the second use of fc_0 is a new call with its own id and name: {frames:?}"
            );
            assert_eq!(result_ids(&frames), vec!["fc_0", "fc_0-2"], "{frames:?}");
        }
    }

    /// The handoff fixture of T14: the parent's turn 1 uses `fc_1` for a normal call;
    /// the handoff response is `[search fc_0, transfer fc_1]` (`ordered` gives the
    /// order of their deltas), and only the transfer gets a `ToolCallItem`. The child
    /// response is `[lookup fc_0, pay fc_1]`.
    fn handoff_fixture(transfer_first: bool) -> Vec<AgentEvent> {
        let search = tc_delta("fc_0", Some("search"), "{\"q\":\"s\"}");
        let transfer = tc_delta("fc_1", Some("transfer_to_billing"), "{}");
        let (first, second) = if transfer_first {
            (transfer, search)
        } else {
            (search, transfer)
        };
        vec![
            turn(1),
            tc_delta("fc_1", Some("balance"), "{\"acct\":1}"),
            tc_item("fc_1", "balance"),
            tc_result("fc_1", "42"),
            turn(2),
            first,
            second,
            tc_item("fc_1", "transfer_to_billing"),
            AgentEvent::HandoffItem {
                from: "triage".to_owned(),
                to: "billing".to_owned(),
            },
            tc_result("fc_1", "transferred to billing"),
            AgentEvent::AgentUpdated {
                agent: "billing".to_owned(),
            },
            turn(1),
            tc_delta("fc_0", Some("lookup"), "{\"id\":7}"),
            tc_delta("fc_1", Some("pay"), "{\"amt\":3}"),
            tc_item("fc_0", "lookup"),
            tc_item("fc_1", "pay"),
            tc_result("fc_0", "found"),
            tc_result("fc_1", "paid"),
            completed(),
        ]
    }

    /// SMA-810 (T14): a handoff child that reuses the parent's provider ids renders
    /// each of its calls with its own name and a fresh AG-UI id, and the transfer
    /// result uses the AG-UI id of the transfer call. No args merge across calls.
    #[test]
    fn a_handoff_child_reusing_ids_renders_its_own_calls() {
        let events = handoff_fixture(false);
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            starts(&frames),
            pairs(&[
                ("fc_1", "balance"),
                ("fc_0", "search"),
                ("fc_1-2", "transfer_to_billing"),
                ("fc_0-2", "lookup"),
                ("fc_1-3", "pay"),
            ]),
            "{frames:?}"
        );
        assert_eq!(
            result_ids(&frames),
            vec!["fc_1", "fc_1-2", "fc_0-2", "fc_1-3"],
            "{frames:?}"
        );
    }

    /// SMA-810 (T14): the same handoff with the transfer delta first, so `search`
    /// stays buffered until the run ends.
    #[test]
    fn a_handoff_child_reusing_ids_renders_its_own_calls_when_search_is_buffered() {
        let events = handoff_fixture(true);
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        let mut got = starts(&frames);
        got.sort();
        assert_eq!(
            got,
            pairs(&[
                ("fc_0", "search"),
                ("fc_0-2", "lookup"),
                ("fc_1", "balance"),
                ("fc_1-2", "transfer_to_billing"),
                ("fc_1-3", "pay"),
            ]),
            "{frames:?}"
        );
        assert_eq!(
            result_ids(&frames),
            vec!["fc_1", "fc_1-2", "fc_0-2", "fc_1-3"],
            "{frames:?}"
        );
    }

    /// SMA-810 (T14): in a merge with no markers, branch B's `TurnStarted` can arrive
    /// between branch A's deltas and A's `ToolCallItem`. With unique provider ids no
    /// occurrence rule fires again, so the frames are exactly the frames of the
    /// mapper before SMA-810 (pinned below from a run of that mapper). There is no
    /// reset at `TurnStarted`, so the name stays and no alias appears.
    #[test]
    fn parallel_branches_with_unique_ids_render_as_today() {
        // Case 1: all of A's deltas arrive before B's `TurnStarted`. One span for
        // `call_a`, with its name, and no second span.
        let complete_before = vec![
            turn(1),
            tc_delta("call_a", Some("lookup"), "{\"q\":"),
            tc_delta("call_a", None, "1}"),
            turn(1),
            tc_item("call_a", "lookup"),
            tc_result("call_a", "ok"),
            completed(),
        ];
        // Case 2: more A deltas arrive after B's `TurnStarted`. The turn boundary
        // closed A's span, so the revisit is a second span of the same id (as in
        // `a_delta_revisiting_a_closed_id_keeps_its_args_and_its_name`), and it
        // keeps the name.
        let continued_after = vec![
            turn(1),
            tc_delta("call_a", Some("lookup"), "{\"q\":"),
            turn(1),
            tc_delta("call_a", None, "1}"),
            tc_item("call_a", "lookup"),
            tc_result("call_a", "ok"),
            completed(),
        ];
        // Frames of the mapper before SMA-810 for each case, recorded from a run of
        // that mapper on these exact inputs.
        let pinned_complete_before = r#"[{"stepName":"turn","type":"STEP_STARTED"},{"toolCallId":"call_a","toolCallName":"lookup","type":"TOOL_CALL_START"},{"delta":"{\"q\":","toolCallId":"call_a","type":"TOOL_CALL_ARGS"},{"delta":"1}","toolCallId":"call_a","type":"TOOL_CALL_ARGS"},{"toolCallId":"call_a","type":"TOOL_CALL_END"},{"stepName":"turn","type":"STEP_FINISHED"},{"stepName":"turn","type":"STEP_STARTED"},{"content":"ok","toolCallId":"call_a","type":"TOOL_CALL_RESULT"},{"stepName":"turn","type":"STEP_FINISHED"},{"runId":"r1","threadId":"t1","type":"RUN_FINISHED"}]"#;
        let pinned_continued_after = r#"[{"stepName":"turn","type":"STEP_STARTED"},{"toolCallId":"call_a","toolCallName":"lookup","type":"TOOL_CALL_START"},{"delta":"{\"q\":","toolCallId":"call_a","type":"TOOL_CALL_ARGS"},{"toolCallId":"call_a","type":"TOOL_CALL_END"},{"stepName":"turn","type":"STEP_FINISHED"},{"stepName":"turn","type":"STEP_STARTED"},{"toolCallId":"call_a","toolCallName":"lookup","type":"TOOL_CALL_START"},{"delta":"1}","toolCallId":"call_a","type":"TOOL_CALL_ARGS"},{"toolCallId":"call_a","type":"TOOL_CALL_END"},{"content":"ok","toolCallId":"call_a","type":"TOOL_CALL_RESULT"},{"stepName":"turn","type":"STEP_FINISHED"},{"runId":"r1","threadId":"t1","type":"RUN_FINISHED"}]"#;
        for (events, pinned) in [
            (complete_before, pinned_complete_before),
            (continued_after, pinned_continued_after),
        ] {
            let frames = frames_of(&events);
            assert_tool_call_nesting(&frames);
            let want: Vec<Value> = serde_json::from_str(pinned).unwrap();
            // The pinned frames are older than the `messageId` of a result (SMA-1066).
            let mut got = frames.clone();
            for f in got.iter_mut().filter(|f| f["type"] == "TOOL_CALL_RESULT") {
                f.as_object_mut().unwrap().remove("messageId").unwrap();
            }
            assert_eq!(got, want, "the frames must not change: {frames:?}");
            assert!(
                starts(&frames)
                    .iter()
                    .all(|(id, name)| id == "call_a" && name == "lookup"),
                "no alias and no \"unknown\" name: {frames:?}"
            );
        }
        let one_span = frames_of(&[
            turn(1),
            tc_delta("call_a", Some("lookup"), "{}"),
            turn(1),
            tc_item("call_a", "lookup"),
        ]);
        assert_eq!(
            starts(&one_span).len(),
            1,
            "the item after the sibling's turn adds no second span: {one_span:?}"
        );
    }

    /// SMA-810 (G5): an alias never equals a provider id that the run already
    /// emitted. The run uses `x-2` as a real provider id, then reuses `x`.
    #[test]
    fn an_alias_skips_an_emitted_provider_id() {
        let events = vec![
            turn(1),
            tc_delta("x-2", Some("real"), "{}"),
            tc_item("x-2", "real"),
            tc_result("x-2", "r0"),
            turn(2),
            tc_delta("x", Some("first"), "{\"n\":1}"),
            tc_item("x", "first"),
            tc_result("x", "r1"),
            turn(3),
            tc_delta("x", Some("second"), "{\"n\":2}"),
            tc_item("x", "second"),
            tc_result("x", "r2"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            starts(&frames),
            pairs(&[("x-2", "real"), ("x", "first"), ("x-3", "second")]),
            "{frames:?}"
        );
        assert_eq!(result_ids(&frames), vec!["x-2", "x", "x-3"], "{frames:?}");
    }

    /// SMA-810 (G5): a `helikon.approval` frame for a reused id carries the AG-UI id
    /// of the current occurrence in `tool_call_id`, so a client can connect it to the
    /// span. `call_id` stays the provider id, which matches `RunDeferred`.
    #[test]
    fn approval_frame_uses_the_current_alias() {
        let events = vec![
            turn(1),
            tc_delta("fc_0", Some("a"), "{}"),
            tc_item("fc_0", "a"),
            tc_result("fc_0", "ra"),
            turn(2),
            tc_delta("fc_0", Some("pay"), "{\"amt\":3}"),
            tc_item("fc_0", "pay"),
            AgentEvent::ApprovalRequested {
                call_id: "fc_0".to_owned(),
                tool: "pay".to_owned(),
                args: serde_json::json!({"amt": 3}),
            },
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        let approval = frames
            .iter()
            .find(|f| f["name"] == "helikon.approval")
            .unwrap();
        assert_eq!(approval["value"]["tool_call_id"], "fc_0-2", "{frames:?}");
        assert_eq!(approval["value"]["call_id"], "fc_0", "{frames:?}");
        assert_eq!(approval["value"]["tool"], "pay", "{frames:?}");
    }

    /// SMA-810: a result for a provider id with no occurrence uses the provider id.
    /// The run counts that id as used, so a later streamed call with the same id gets
    /// an alias, and the client sees two different ids.
    #[test]
    fn a_result_with_no_occurrence_reserves_its_id() {
        let events = vec![
            turn(1),
            tc_result("fc_0", "orphan"),
            turn(2),
            tc_delta("fc_0", Some("lookup"), "{}"),
            tc_item("fc_0", "lookup"),
            tc_result("fc_0", "found"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            starts(&frames),
            pairs(&[("fc_0-2", "lookup")]),
            "{frames:?}"
        );
        assert_eq!(result_ids(&frames), vec!["fc_0", "fc_0-2"], "{frames:?}");
    }

    /// SMA-810 (G5): a result with no occurrence whose provider id the run already
    /// emitted (here as the alias `x-2` of another call) gets a new AG-UI id by the
    /// same smallest-unused rule, so it does not attach to that other call.
    #[test]
    fn a_result_with_no_occurrence_never_reuses_an_emitted_id() {
        let events = vec![
            turn(1),
            tc_delta("x", Some("a"), "{}"),
            tc_item("x", "a"),
            tc_result("x", "ra"),
            turn(2),
            tc_delta("x", Some("b"), "{}"),
            tc_item("x", "b"),
            tc_result("x", "rb"),
            turn(3),
            tc_result("x-2", "orphan"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            starts(&frames),
            pairs(&[("x", "a"), ("x-2", "b")]),
            "{frames:?}"
        );
        assert_eq!(result_ids(&frames), vec!["x", "x-2", "x-2-2"], "{frames:?}");
    }

    /// SMA-810 (G5): core drops the non-transfer calls of a handoff response, so
    /// `search fc_0` never gets a `ToolCallItem`. The child's first delta for `fc_0`
    /// has no name, so the mapper holds it. The next delta carries the name `lookup`:
    /// it starts a new occurrence `fc_0-2`, and the held chunk is its first args. The
    /// `search` span keeps only its own args. The transfer result uses the
    /// transfer's id.
    #[test]
    fn a_held_chunk_after_a_handoff_goes_to_the_call_that_its_name_starts() {
        let events = vec![
            turn(1),
            tc_delta("fc_0", Some("search"), "{\"q\":\"s\"}"),
            tc_delta("fc_1", Some("transfer_to_billing"), "{}"),
            tc_item("fc_1", "transfer_to_billing"),
            AgentEvent::HandoffItem {
                from: "triage".to_owned(),
                to: "billing".to_owned(),
            },
            tc_result("fc_1", "transferred to billing"),
            AgentEvent::AgentUpdated {
                agent: "billing".to_owned(),
            },
            turn(1),
            tc_delta("fc_0", None, "{\"id\":"),
            tc_delta("fc_0", Some("lookup"), "7}"),
            tc_item("fc_0", "lookup"),
            tc_result("fc_0", "found"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            starts(&frames),
            pairs(&[
                ("fc_0", "search"),
                ("fc_1", "transfer_to_billing"),
                ("fc_0-2", "lookup"),
            ]),
            "{frames:?}"
        );
        let args_of = |id: &str| -> String {
            frames
                .iter()
                .filter(|f| f["type"] == "TOOL_CALL_ARGS" && f["toolCallId"] == id)
                .map(|f| f["delta"].as_str().unwrap())
                .collect()
        };
        assert_eq!(args_of("fc_0"), "{\"q\":\"s\"}", "{frames:?}");
        assert_eq!(args_of("fc_0-2"), "{\"id\":7}", "{frames:?}");
        assert_eq!(result_ids(&frames), vec!["fc_1", "fc_0-2"], "{frames:?}");
    }

    /// SMA-810 (G5): in a merge with no markers, branch B hands off while branch A's call
    /// `a` has its deltas but not its item. The `HandoffItem` changes nothing for
    /// `a`: A's unnamed chunk after the handoff is held, and A's item gives it to `a`.
    /// With unique provider ids the frames are exactly the frames of the mapper
    /// before SMA-810: one span `a` named `lookup` with all of its args, and the
    /// result on `a`. No alias `a-2` appears.
    #[test]
    fn a_sibling_call_across_a_handoff_keeps_its_span_and_its_id() {
        let handoff = AgentEvent::HandoffItem {
            from: "triage".to_owned(),
            to: "billing".to_owned(),
        };
        let events = vec![
            turn(1),
            turn(1),
            tc_delta("t", Some("transfer_to_billing"), "{}"),
            tc_delta("a", Some("lookup"), "{\"q\":"),
            tc_delta("a", None, "1,"),
            tc_item("t", "transfer_to_billing"),
            handoff.clone(),
            tc_result("t", "transferred to billing"),
            tc_delta("a", None, "\"r\":2}"),
            tc_item("a", "lookup"),
            tc_result("a", "found"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        let ids = message_ids(&frames);
        assert_eq!(
            frames,
            vec![
                event::step_started("turn"),
                event::step_finished("turn"),
                event::step_started("turn"),
                event::tool_call_start("t", "transfer_to_billing", ""),
                event::tool_call_args("t", "{}"),
                event::tool_call_end("t"),
                event::custom("helikon.handoff", to_value(&handoff)),
                event::tool_call_result(&ids[0], "t", "transferred to billing"),
                event::tool_call_start("a", "lookup", ""),
                event::tool_call_args("a", "{\"q\":1,"),
                event::tool_call_args("a", "\"r\":2}"),
                event::tool_call_end("a"),
                event::tool_call_result(&ids[1], "a", "found"),
                event::step_finished("turn"),
                event::run_finished("t1", "r1"),
            ],
        );
    }

    /// SMA-810 (G5): branch A streams an unnamed chunk for `a`, buffered while B's
    /// transfer call is open, before the handoff of branch B. A's first name comes after the handoff. It is the first name of the
    /// current occurrence, so the held chunk stays on `a`: one span, no alias.
    #[test]
    fn a_late_first_name_after_a_handoff_stays_on_its_call() {
        let events = vec![
            turn(1),
            turn(1),
            tc_delta("t", Some("transfer_to_billing"), "{}"),
            tc_delta("a", None, "{\"q\":"),
            tc_item("t", "transfer_to_billing"),
            AgentEvent::HandoffItem {
                from: "triage".to_owned(),
                to: "billing".to_owned(),
            },
            tc_result("t", "transferred to billing"),
            tc_delta("a", None, "1,"),
            tc_delta("a", Some("lookup"), "\"r\":2}"),
            tc_item("a", "lookup"),
            tc_result("a", "found"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            starts(&frames),
            pairs(&[("t", "transfer_to_billing"), ("a", "lookup")]),
            "{frames:?}"
        );
        let args: String = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_ARGS" && f["toolCallId"] == "a")
            .map(|f| f["delta"].as_str().unwrap())
            .collect();
        assert_eq!(args, "{\"q\":1,\"r\":2}", "{frames:?}");
        assert_eq!(result_ids(&frames), vec!["t", "a"], "{frames:?}");
    }

    /// SMA-810 (G5): pins an accepted limit (see the spec section "PR review changes").
    /// A dropped unnamed call and a child call with the same id give two spans with one
    /// id, the same frames as on `main`. This is not well-formed, so the oracle is not used.
    #[test]
    fn a_dropped_unnamed_call_and_a_reused_child_id_behave_as_on_main() {
        let events = vec![
            turn(1),
            tc_delta("fc_0", None, "{\"q\":"),
            tc_delta("fc_1", Some("transfer_to_billing"), "{}"),
            tc_item("fc_1", "transfer_to_billing"),
            AgentEvent::HandoffItem {
                from: "triage".to_owned(),
                to: "billing".to_owned(),
            },
            tc_result("fc_1", "transferred to billing"),
            turn(2),
            tc_delta("fc_0", Some("lookup"), "1}"),
            tc_item("fc_0", "lookup"),
            tc_result("fc_0", "found"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_call_nesting(&frames);
        assert_eq!(
            starts(&frames),
            pairs(&[
                ("fc_0", "unknown"),
                ("fc_1", "transfer_to_billing"),
                ("fc_0", "lookup")
            ]),
            "{frames:?}"
        );
        let args: Vec<(&str, &str)> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_ARGS")
            .map(|f| {
                (
                    f["toolCallId"].as_str().unwrap(),
                    f["delta"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            args,
            vec![("fc_0", "{\"q\":"), ("fc_1", "{}"), ("fc_0", "1}")],
            "{frames:?}"
        );
        assert_eq!(result_ids(&frames), vec!["fc_1", "fc_0"], "{frames:?}");
    }

    /// SMA-810 (G5): the run ends while chunks are held and no name or item decided
    /// them. They go to the current occurrence, so no args chunk is lost.
    #[test]
    fn held_chunks_go_to_the_current_occurrence_at_the_run_end() {
        let events = vec![
            turn(1),
            tc_delta("t", Some("transfer_to_billing"), "{}"),
            tc_delta("a", Some("lookup"), "{\"q\":"),
            tc_item("t", "transfer_to_billing"),
            AgentEvent::HandoffItem {
                from: "triage".to_owned(),
                to: "billing".to_owned(),
            },
            tc_delta("a", None, "1}"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_call_nesting(&frames);
        let args: String = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_ARGS" && f["toolCallId"] == "a")
            .map(|f| f["delta"].as_str().unwrap())
            .collect();
        assert_eq!(args, "{\"q\":1}", "{frames:?}");
        assert_eq!(
            starts(&frames),
            pairs(&[("t", "transfer_to_billing"), ("a", "lookup")]),
            "no alias: {frames:?}"
        );
    }

    /// SMA-810 (G5): a result for a call that is still buffered (only possible in a
    /// merge with no markers) flushes that call first, with its name, so the result never
    /// precedes its own span.
    #[test]
    fn a_result_for_a_buffered_call_flushes_it_with_its_name() {
        let events = vec![
            tc_delta("a", Some("first"), "1"),
            tc_delta("b", Some("second"), "2"),
            tc_result("b", "done"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            kinds_of(&frames),
            vec![
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "TOOL_CALL_RESULT",
                "RUN_FINISHED",
            ],
            "{frames:?}"
        );
        assert_eq!(
            starts(&frames),
            pairs(&[("a", "first"), ("b", "second")]),
            "{frames:?}"
        );
    }

    /// SMA-810 (G5): an item-only call `x` (a non-streaming provider), then a
    /// streamed call that reuses `x` (for example a handoff to an agent on a
    /// streaming provider). The name-carrying delta after the item proves a new call,
    /// so the second call gets its own AG-UI id, name and span.
    #[test]
    fn a_streamed_reuse_of_an_item_only_call_id_gets_its_own_span() {
        let events = vec![
            turn(1),
            tc_item("x", "a"),
            tc_result("x", "ra"),
            turn(2),
            tc_delta("x", Some("b"), "{\"k\":1}"),
            tc_item("x", "b"),
            tc_result("x", "rb"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            starts(&frames),
            pairs(&[("x", "a"), ("x-2", "b")]),
            "{frames:?}"
        );
        assert_eq!(result_ids(&frames), vec!["x", "x-2"], "{frames:?}");
    }

    /// A first-use call whose first delta has no name streams live, as before
    /// SMA-810: the first delta opens the span with `"unknown"`, and the later name
    /// does not change the START that the client already has.
    #[test]
    fn a_first_use_call_with_an_unnamed_first_delta_streams_live() {
        let events = vec![
            turn(1),
            tc_delta("y", None, "{\"q\":"),
            tc_delta("y", Some("b"), "1}"),
            tc_item("y", "b"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            frames,
            vec![
                event::step_started("turn"),
                event::tool_call_start("y", "unknown", ""),
                event::tool_call_args("y", "{\"q\":"),
                event::tool_call_args("y", "1}"),
                event::tool_call_end("y"),
                event::step_finished("turn"),
                event::run_finished("t1", "r1"),
            ],
        );
    }

    /// SMA-810 (G5): core lets `name: Some` arrive on a later delta than the first
    /// args chunk (`paigasus-helikon-core/src/model.rs`). After the item of the first
    /// `x`, an unnamed delta for `x` already starts the new occurrence, and the name
    /// that arrives later belongs to that occurrence.
    #[test]
    fn an_unnamed_first_delta_after_the_item_starts_a_new_occurrence() {
        let events = vec![
            turn(1),
            tc_delta("x", Some("a"), "{}"),
            tc_item("x", "a"),
            tc_result("x", "ra"),
            turn(2),
            tc_delta("x", None, "{\"q\":"),
            tc_delta("x", Some("b"), "1}"),
            tc_item("x", "b"),
            tc_result("x", "rb"),
            completed(),
        ];
        let frames = frames_of(&events);
        assert_tool_calls_well_formed(&events, &frames);
        assert_eq!(
            starts(&frames),
            pairs(&[("x", "a"), ("x-2", "b")]),
            "{frames:?}"
        );
        let args: String = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_ARGS" && f["toolCallId"] == "x-2")
            .map(|f| f["delta"].as_str().unwrap())
            .collect();
        assert_eq!(args, "{\"q\":1}", "{frames:?}");
        assert_eq!(result_ids(&frames), vec!["x", "x-2"], "{frames:?}");
    }

    /// The ids of the frames that open a message or are one, in frame order.
    fn message_ids(frames: &[Value]) -> Vec<String> {
        frames
            .iter()
            .filter(|f| {
                matches!(
                    f["type"].as_str().unwrap(),
                    "TEXT_MESSAGE_START" | "REASONING_MESSAGE_START" | "TOOL_CALL_RESULT"
                )
            })
            .map(|f| f["messageId"].as_str().unwrap().to_owned())
            .collect()
    }

    /// One run with reasoning, text, a tool round and a second turn.
    fn full_run() -> Vec<AgentEvent> {
        vec![
            turn(1),
            AgentEvent::ReasoningDelta {
                text: "hm".to_owned(),
            },
            AgentEvent::TokenDelta {
                text: "I search".to_owned(),
            },
            tc_delta("fc_0", Some("search"), "{}"),
            tc_item("fc_0", "search"),
            tc_result("fc_0", "found"),
            turn(2),
            AgentEvent::ReasoningDelta {
                text: "again".to_owned(),
            },
            tc_delta("c2", Some("search"), "{}"),
            tc_item("c2", "search"),
            tc_result("c2", "found"),
            completed(),
        ]
    }

    /// AG-UI 1.0: a `messageId` is unique within its thread, not only within a run.
    #[test]
    fn two_runs_of_one_thread_share_no_message_id() {
        let mut ids = message_ids(&frames_of(&full_run()));
        ids.extend(message_ids(&frames_of(&full_run())));
        assert_eq!(ids.len(), 10);
        let unique: HashSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
    }

    /// Gemini numbers its calls per response, so a later run of a thread can use an id
    /// that the history already has.
    #[test]
    fn a_call_does_not_take_a_tool_call_id_of_the_history() {
        let history = HashSet::from(["fc_0".to_owned()]);
        let mut m = Checked::new(EventMapper::new(
            "t1".to_owned(),
            "r2".to_owned(),
            None,
            history,
        ));
        let frames: Vec<Value> = full_run().iter().flat_map(|e| m.push(e)).collect();
        let ids: Vec<&str> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_START" || f["type"] == "TOOL_CALL_RESULT")
            .map(|f| f["toolCallId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["fc_0-2", "fc_0-2", "c2", "c2"]);
    }

    /// The client sends the id back in the history, and it then goes to the vendor of
    /// the model. Anthropic accepts only `^[a-zA-Z0-9_-]+$`.
    #[test]
    fn an_alias_has_only_characters_that_each_vendor_accepts() {
        let mut m = mapper();
        m.mapper.run.used_ids.insert("fc_0".to_owned());
        let alias = m.mapper.run.unused_id("fc_0");
        assert_ne!(alias, "fc_0");
        assert!(
            alias
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "{alias}"
        );
    }

    /// A client puts a call into its parent message. So the parent is the text message
    /// of the same turn, never a reasoning message and never a message of a turn before.
    #[test]
    fn the_parent_of_a_call_is_the_text_message_of_its_turn() {
        let frames = frames_of(&full_run());
        let text = frames
            .iter()
            .find(|f| f["type"] == "TEXT_MESSAGE_START")
            .unwrap();
        let parents: Vec<Option<&Value>> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_START")
            .map(|f| f.get("parentMessageId"))
            .collect();
        assert_eq!(parents, [Some(&text["messageId"]), None]);
    }

    /// The call `b` is buffered while `a` is open. A sibling with no marker starts a turn before
    /// `b` opens, and `b` keeps the parent of its own turn.
    #[test]
    fn a_buffered_call_keeps_its_parent_across_a_parallel_turn() {
        let frames = frames_of(&[
            turn(1),
            AgentEvent::TokenDelta {
                text: "I search".to_owned(),
            },
            tc_delta("a", Some("search"), "{}"),
            tc_delta("b", Some("search"), "{}"),
            turn(1),
            tc_item("a", "search"),
            tc_item("b", "search"),
            completed(),
        ]);
        let text = &message_ids(&frames)[0];
        let parents: Vec<&Value> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_START")
            .map(|f| &f["parentMessageId"])
            .collect();
        assert_eq!(parents, [text, text]);
    }

    /// Each event that the mapper can emit is valid under the AG-UI 1.0 schema. The
    /// schema refuses an unknown event type, a missing field and an unknown field.
    ///
    /// Provenance of `tests/fixtures/ag-ui-1.0-schema.json`: downloaded from
    /// <https://docs.ag-ui.com/spec/1.0/schema.json> on 2026-12-28. Removed, added and
    /// changed: nothing.
    fn assert_valid(frames: &[Value]) {
        let mut schema: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/ag-ui-1.0-schema.json"))
                .unwrap();
        schema["$ref"] = Value::String("#/$defs/Event".to_owned());
        let validator = jsonschema::validator_for(&schema).unwrap();
        // The check itself works: the event that 1.0 retired is not valid, and a run
        // frame has no source.
        assert!(!validator.is_valid(&serde_json::json!({
            "type": "THINKING_TEXT_MESSAGE_START", "messageId": "m"
        })));
        assert!(!validator.is_valid(&serde_json::json!({
            "type": "RUN_ERROR", "message": "m", "subagentRunId": "s"
        })));
        for frame in frames {
            assert!(
                validator.is_valid(frame),
                "{frame}: {:?}",
                validator
                    .iter_errors(frame)
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
            );
        }
    }

    /// Two branches of the branch `par` run at the same time, and each has all kinds of
    /// frames.
    #[test]
    fn each_branch_frame_is_valid_under_the_ag_ui_1_0_schema() {
        let mut events = vec![AgentEvent::RunStarted {
            agent: "par".to_owned(),
        }];
        for event in full_run() {
            if matches!(event, AgentEvent::RunCompleted { .. }) {
                break;
            }
            events.extend([at("par/a"), event.clone(), at("par/b"), event]);
        }
        events.extend([at("par"), updated("next"), at(""), completed()]);
        let frames = frames_of(&events);
        assert_valid(&frames);
        let tagged: HashSet<&str> = frames
            .iter()
            .filter(|f| f.get("subagentRunId").is_some())
            .map(|f| f["type"].as_str().unwrap())
            .collect();
        let untagged: Vec<&str> = kinds_of(&frames)
            .into_iter()
            .filter(|kind| !tagged.contains(kind))
            .collect();
        assert_eq!(untagged, ["RUN_STARTED", "RUN_FINISHED"]);
        // `RUN_ERROR` is the other frame with no source.
        assert_eq!(tagged.len(), 15, "{tagged:?}");
    }

    #[test]
    fn each_event_is_valid_under_the_ag_ui_1_0_schema() {
        let mut events = vec![AgentEvent::RunStarted {
            agent: "a".to_owned(),
        }];
        events.extend(full_run());
        let mut frames = frames_of(&events);
        frames.extend(frames_of(&[
            AgentEvent::MessageOutput {
                item: assistant("all at once"),
            },
            AgentEvent::RunStopped {
                reason: "host".to_owned(),
                usage: TokenUsage::default(),
            },
        ]));
        frames.extend(frames_of(&[AgentEvent::RunFailed {
            error: "boom".to_owned(),
        }]));
        let call = paigasus_helikon_core::PendingToolCall::new(
            "i1",
            "c1",
            "pay",
            serde_json::json!({"amount": 5}),
            "",
            vec!["root".to_owned()],
        );
        let interrupt = event::tool_approval(&call, "c1", true, "2026-12-28T00:00:00Z");
        frames.extend(mapper().interrupted(vec![interrupt]));
        frames.push(event::run_started("t1", "r1", Some("r0")));
        assert_valid(&frames);

        // A new event constructor must come into this list, and into the frames above.
        let seen: std::collections::BTreeSet<&str> = kinds_of(&frames).into_iter().collect();
        let all = [
            "CUSTOM",
            "REASONING_END",
            "REASONING_MESSAGE_CONTENT",
            "REASONING_MESSAGE_END",
            "REASONING_MESSAGE_START",
            "REASONING_START",
            "RUN_ERROR",
            "RUN_FINISHED",
            "RUN_STARTED",
            "STEP_FINISHED",
            "STEP_STARTED",
            "TEXT_MESSAGE_CONTENT",
            "TEXT_MESSAGE_END",
            "TEXT_MESSAGE_START",
            "TOOL_CALL_ARGS",
            "TOOL_CALL_END",
            "TOOL_CALL_RESULT",
            "TOOL_CALL_START",
        ];
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), all);
        let source = include_str!("types.rs");
        let constructors = source
            .split("pub(crate) mod event {")
            .nth(1)
            .unwrap()
            .split("#[cfg(test)]")
            .next()
            .unwrap()
            .split("\"type\": \"")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap())
            .filter(|name| !["cancelled", "interrupt", "object", "boolean"].contains(name))
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(constructors.into_iter().collect::<Vec<_>>(), all);
    }

    /// A run that waits for an approval is not a success, also when nobody can answer.
    #[test]
    fn a_deferred_run_with_no_interrupts_is_an_error() {
        let frames = frames_of(&[
            tc_delta("c1", Some("pay"), "{}"),
            AgentEvent::RunDeferred {
                calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ]);
        assert_eq!(
            kinds_of(&frames),
            [
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "RUN_ERROR"
            ]
        );
    }

    /// `finish` ends a run one time, and only if the run did not end by itself.
    #[test]
    fn finish_gives_a_terminal_event_only_when_one_is_missing() {
        let mut m = mapper();
        m.push(&AgentEvent::TokenDelta {
            text: "x".to_owned(),
        });
        assert_eq!(kinds_of(&m.finish()), ["TEXT_MESSAGE_END", "RUN_ERROR"]);
        assert!(m.finish().is_empty());

        for terminal in [
            completed(),
            AgentEvent::RunStopped {
                reason: "host".to_owned(),
                usage: TokenUsage::default(),
            },
            AgentEvent::RunFailed {
                error: "boom".to_owned(),
            },
            AgentEvent::RunDeferred {
                calls: Vec::new(),
                usage: TokenUsage::default(),
            },
        ] {
            let mut m = mapper();
            m.push(&terminal);
            assert!(m.finish().is_empty(), "{terminal:?}");
        }

        let mut m = mapper();
        m.interrupted(Vec::new());
        assert!(m.finish().is_empty());
    }

    /// A stopped run is not a success (AG-UI 1.0, "Cancelled runs").
    #[test]
    fn a_stopped_run_has_the_cancelled_outcome() {
        let frames = frames_of(&[AgentEvent::RunStopped {
            reason: "host".to_owned(),
            usage: TokenUsage::default(),
        }]);
        assert_eq!(kinds_of(&frames), ["CUSTOM", "RUN_FINISHED"]);
        assert_eq!(frames[1]["outcome"]["type"], "cancelled");
    }

    // Partial deltas (SMA-1131).

    fn run_mapper(mut mapper: Checked, events: &[AgentEvent]) -> Vec<Value> {
        let mut out = Vec::new();
        for e in events {
            out.extend(mapper.push(e));
        }
        mapper.close_all(&mut out);
        out
    }

    fn d(text: &str) -> AgentEvent {
        AgentEvent::TokenDelta {
            text: text.to_owned(),
        }
    }

    fn u() -> AgentEvent {
        AgentEvent::ModelUsage {
            usage: TokenUsage::default(),
        }
    }

    fn m(text: &str, agent: Option<&str>) -> AgentEvent {
        AgentEvent::MessageOutput {
            item: Item::AssistantMessage {
                content: vec![ContentPart::Text {
                    text: text.to_owned(),
                }],
                agent: agent.map(str::to_owned),
            },
        }
    }

    fn updated(agent: &str) -> AgentEvent {
        AgentEvent::AgentUpdated {
            agent: agent.to_owned(),
        }
    }

    /// The messages as `(id, content)` and the calls as `(id, name, arguments)`.
    type ClientState = (Vec<(String, String)>, Vec<(String, String, String)>);

    /// The `subagentRunId` of a frame. `None` is the run itself.
    type Owner = Option<String>;

    /// The kind and the id of an item. The kinds have separate ids.
    type ItemId = (&'static str, String);

    /// Does what `@ag-ui/client` 1.0.9 does: it keeps messages and calls by id, in the
    /// order of their first START, and a second START of an id appends. It refuses each
    /// frame that breaks the protocol. Items of two owners can be open together.
    #[derive(Default)]
    struct Client {
        state: ClientState,
        open: HashSet<ItemId>,
        /// The owner of each item that started.
        owners: HashMap<ItemId, Owner>,
        /// What each `messageId` is. Only a text message can start again.
        messages: HashMap<String, &'static str>,
        /// The name and the owner of each open step.
        steps: HashSet<(String, Owner)>,
        ended: bool,
    }

    impl Client {
        /// The open items of `owner`.
        fn open_of(&self, owner: &Owner) -> Vec<&ItemId> {
            let open = self.open.iter();
            open.filter(|item| self.owners[*item] == *owner).collect()
        }

        fn start(&mut self, item: ItemId, owner: Owner) {
            // A reasoning message is in its span, and the two have one id.
            let around = ("reasoning span", item.1.clone());
            let want = match item.0 {
                "reasoning" => vec![&around],
                _ => Vec::new(),
            };
            assert_eq!(self.open_of(&owner), want, "open at the START of {item:?}");
            self.open.insert(item.clone());
            let known = self.owners.entry(item.clone()).or_insert(owner.clone());
            assert_eq!(*known, owner, "{item:?} changed its owner");
        }

        /// A frame that takes a new `messageId`.
        fn new_message(&mut self, id: String, kind: &'static str) {
            let known = self.messages.insert(id.clone(), kind);
            assert_eq!(
                known, None,
                "the {kind} {id} uses the id of another message"
            );
        }

        /// A content or end frame.
        fn within(&self, item: &ItemId, owner: &Owner) {
            assert!(self.open.contains(item), "a frame for the closed {item:?}");
            assert_eq!(self.owners[item], *owner, "{item:?} changed its owner");
        }

        fn end(&mut self, item: &ItemId, owner: &Owner) {
            self.within(item, owner);
            self.open.remove(item);
        }

        fn apply(&mut self, f: &Value) {
            assert!(!self.ended, "a frame after the end of the run: {f}");
            let text = |key: &str| f[key].as_str().unwrap().to_owned();
            let owner: Owner = f.get("subagentRunId").map(|tag| {
                tag.as_str()
                    .unwrap_or_else(|| panic!("the tag is not a string: {f}"))
                    .to_owned()
            });
            let message = |kind| (kind, text("messageId"));
            let call = || ("call", text("toolCallId"));
            match f["type"].as_str().unwrap() {
                "TEXT_MESSAGE_START" => {
                    let id = text("messageId");
                    self.start(message("text"), owner);
                    if self.messages.get(&id) != Some(&"text") {
                        self.new_message(id.clone(), "text");
                        self.state.0.push((id, String::new()));
                    }
                }
                "TEXT_MESSAGE_CONTENT" => {
                    let id = text("messageId");
                    self.within(&message("text"), &owner);
                    let entry = self.state.0.iter_mut().find(|(known, _)| *known == id);
                    entry.unwrap().1.push_str(&text("delta"));
                }
                "TEXT_MESSAGE_END" => self.end(&message("text"), &owner),
                "REASONING_START" => {
                    self.new_message(text("messageId"), "reasoning");
                    self.start(message("reasoning span"), owner);
                }
                "REASONING_END" => self.end(&message("reasoning span"), &owner),
                "REASONING_MESSAGE_START" => self.start(message("reasoning"), owner),
                "REASONING_MESSAGE_CONTENT" => self.within(&message("reasoning"), &owner),
                "REASONING_MESSAGE_END" => self.end(&message("reasoning"), &owner),
                "TOOL_CALL_START" => {
                    if f.get("parentMessageId").is_some() {
                        let parent = self.owners.get(&("text", text("parentMessageId")));
                        assert_eq!(parent, Some(&owner), "the owner of the parent: {f}");
                    }
                    let id = text("toolCallId");
                    self.start(call(), owner);
                    if !self.state.1.iter().any(|known| known.0 == id) {
                        self.state.1.push((id, text("toolCallName"), String::new()));
                    }
                }
                "TOOL_CALL_ARGS" => {
                    let id = text("toolCallId");
                    self.within(&call(), &owner);
                    let entry = self.state.1.iter_mut().find(|known| known.0 == id);
                    entry.unwrap().2.push_str(&text("delta"));
                }
                "TOOL_CALL_END" => self.end(&call(), &owner),
                // The call can be from an earlier run.
                "TOOL_CALL_RESULT" => {
                    self.new_message(text("messageId"), "result");
                    if let Some(known) = self.owners.get(&call()) {
                        assert_eq!(*known, owner, "the owner of the result: {f}");
                    }
                }
                "STEP_STARTED" => {
                    let step = (text("stepName"), owner);
                    assert!(self.steps.insert(step), "a second open step: {f}");
                }
                "STEP_FINISHED" => {
                    let step = (text("stepName"), owner);
                    assert!(self.steps.remove(&step), "no open step: {f}");
                }
                "CUSTOM" => {}
                "RUN_STARTED" => assert_eq!(owner, None, "{f}"),
                "RUN_FINISHED" | "RUN_ERROR" => {
                    assert_eq!(owner, None, "{f}");
                    assert!(self.open.is_empty(), "open at the end: {:?}", self.open);
                    assert!(self.steps.is_empty(), "open at the end: {:?}", self.steps);
                    self.ended = true;
                }
                other => panic!("an unknown frame: {other}"),
            }
        }
    }

    fn client_state(frames: &[Value]) -> ClientState {
        let mut client = Client::default();
        for frame in frames {
            client.apply(frame);
        }
        client.state
    }

    fn texts(frames: &[Value]) -> Vec<String> {
        client_state(frames)
            .0
            .into_iter()
            .map(|(_, text)| text)
            .collect()
    }

    fn start_ids(frames: &[Value], kind: &str, key: &str) -> Vec<String> {
        frames
            .iter()
            .filter(|f| f["type"] == kind)
            .map(|f| f[key].as_str().unwrap().to_owned())
            .collect()
    }

    fn call_starts(frames: &[Value]) -> Vec<String> {
        start_ids(frames, "TOOL_CALL_START", "toolCallId")
    }

    fn message_starts(frames: &[Value]) -> Vec<String> {
        start_ids(frames, "TEXT_MESSAGE_START", "messageId")
    }

    fn cut_message_events() -> Vec<AgentEvent> {
        vec![d("Wor"), turn(2), u(), m("World", None)]
    }

    #[test]
    fn a_cut_message_continues_its_message() {
        let frames = run_mapper(mapper(), &cut_message_events());
        assert_eq!(texts(&frames), ["World"]);
        let starts = message_starts(&frames);
        assert_eq!(starts.len(), 2, "{frames:?}");
        assert_eq!(starts[0], starts[1]);
    }

    #[test]
    fn an_open_message_continues_with_no_second_start() {
        let frames = run_mapper(mapper(), &[d("Wor"), u(), m("World", None)]);
        assert_eq!(texts(&frames), ["World"]);
        assert_eq!(message_starts(&frames).len(), 1, "{frames:?}");
    }

    #[test]
    fn a_mixed_message_with_no_markers_comes_in_full() {
        let frames = run_mapper(mapper(), &[d("Hel"), d("Wor"), u(), m("World", None)]);
        assert_eq!(texts(&frames), ["HelWor", "World"]);
    }

    #[test]
    fn a_message_with_no_deltas_after_sibling_deltas() {
        let frames = run_mapper(mapper(), &[d("Hel"), u(), m("World", None)]);
        assert_eq!(texts(&frames), ["Hel", "World"]);
    }

    #[test]
    fn interleaved_deltas_do_not_repeat() {
        let frames = run_mapper(
            mapper(),
            &[
                d("Hel"),
                d("Wor"),
                d("lo"),
                d("ld"),
                u(),
                m("Hello", None),
                u(),
                m("World", None),
            ],
        );
        assert_eq!(texts(&frames), ["HelWorlold"]);
    }

    #[test]
    fn a_graph_answer_comes_once() {
        let frames = run_mapper(
            mapper(),
            &[d("hi"), u(), m("hi", Some("sink")), m("hi", Some("graph"))],
        );
        assert_eq!(texts(&frames), ["hi"]);
    }

    #[test]
    fn a_summary_comes_out_as_before() {
        let frames = run_mapper(
            mapper(),
            &[
                d("hi"),
                u(),
                m("hi", Some("a")),
                m(r#"{"a":"hi"}"#, Some("par")),
            ],
        );
        assert_eq!(texts(&frames), ["hi", r#"{"a":"hi"}"#]);
    }

    #[test]
    fn equal_texts_of_a_sequence_both_come_out() {
        let frames = run_mapper(
            mapper(),
            &[m("hi", Some("a")), updated("b"), m("hi", Some("b"))],
        );
        assert_eq!(texts(&frames), ["hi", "hi"]);
    }

    /// The messages of a run with no cut.
    fn whole_texts(events: &[AgentEvent]) -> Vec<String> {
        texts(&run_mapper(mapper(), events))
    }

    #[test]
    fn a_wrapper_message_after_a_streaming_agent_comes_out() {
        let events = [
            d("Draft."),
            u(),
            m("Draft.", Some("a")),
            updated("b"),
            u(),
            m("Safe answer.", Some("b")),
        ];
        assert_eq!(whole_texts(&events), ["Draft.", "Safe answer."]);
    }

    #[test]
    fn a_graph_repeats_no_unnamed_message() {
        let events = [
            d("Balance 42."),
            m("Balance 42.", None),
            m("Balance 42.", Some("graph")),
        ];
        assert_eq!(whole_texts(&events), ["Balance 42."]);
    }

    /// Each finished message closes the open one, so the deltas give two messages. This
    /// split has not changed.
    #[test]
    fn a_summary_of_unnamed_messages_comes_out_once() {
        let summary = r#"{"a":"Rent.","b":"Food."}"#;
        let events = [
            d("Rent."),
            m("Rent.", None),
            d("Food."),
            m("Food.", None),
            m(summary, Some("par")),
        ];
        assert_eq!(whole_texts(&events), ["Rent.", "Food.", summary]);
    }

    #[test]
    fn a_trimmed_message_of_a_custom_agent_does_not_repeat() {
        let events = [d("Hello "), d("world\n"), m("Hello world", Some("a"))];
        assert_eq!(whole_texts(&events), ["Hello world\n"]);
    }

    #[test]
    fn a_wrapper_message_after_a_trimmed_message_comes_out() {
        let events = [
            d("Hello "),
            d("world\n"),
            m("Hello world", Some("a")),
            updated("b"),
            u(),
            m("Safe answer", Some("b")),
        ];
        assert_eq!(whole_texts(&events), ["Hello world\n", "Safe answer"]);
    }

    #[test]
    fn a_streamed_json_object_does_not_repeat() {
        let events = [
            d(r#"{"error":"#),
            d(r#"""}"#),
            m(r#"{"error":""}"#, Some("a")),
        ];
        assert_eq!(whole_texts(&events), [r#"{"error":""}"#]);
    }

    #[test]
    fn a_corrected_end_of_a_custom_agent_stays_out() {
        let events = [d("Total "), d("41"), m("Total 42.", Some("a"))];
        assert_eq!(whole_texts(&events), ["Total 41"]);
    }

    #[test]
    fn a_continued_message_is_the_parent_of_the_next_call() {
        let mut events = cut_message_events();
        events.push(tc_item("b_1", "lookup"));
        let frames = run_mapper(mapper(), &events);
        let parent = &frames
            .iter()
            .find(|f| f["type"] == "TOOL_CALL_START")
            .unwrap()["parentMessageId"];
        assert_eq!(*parent, message_starts(&frames)[0], "{frames:?}");
    }

    /// The parent of a call is a message that the deltas opened, or its continuation.
    #[test]
    fn a_new_message_for_the_rest_is_not_the_parent_of_the_next_call() {
        let events = [d("Hel"), u(), m("World", None), lookup_item("b_1", &abc())];
        let frames = run_mapper(mapper(), &events);
        let messages = message_starts(&frames);
        assert_eq!(messages.len(), 2, "{frames:?}");
        let (_, starts) = call_of(&frames, "b_1");
        assert_eq!(starts[0]["parentMessageId"], messages[0], "{frames:?}");
    }

    /// The usual form of a cut model turn: a text and a call, both with a missing end.
    #[test]
    fn a_cut_turn_with_a_text_and_a_call_is_completed() {
        let events = [
            d("Wor"),
            cut_delta(),
            u(),
            m("World", None),
            lookup_item("b_1", &abc()),
        ];
        let frames = run_mapper(mapper(), &events);
        assert_eq!(texts(&frames), ["World"]);
        assert_eq!(client_state(&frames).1.len(), 1, "{frames:?}");
        let (args, starts) = call_of(&frames, "b_1");
        assert_eq!(args, abc());
        assert_eq!(
            kinds_of(&frames),
            [
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
            ]
        );
        for start in starts {
            assert_eq!(start["parentMessageId"], message_starts(&frames)[0]);
        }
    }

    // Partial tool calls.

    fn lookup_item(call_id: &str, args: &Value) -> AgentEvent {
        AgentEvent::ToolCallItem {
            item: Item::ToolCall {
                call_id: call_id.to_owned(),
                name: "lookup".to_owned(),
                args: args.clone(),
            },
        }
    }

    fn abc() -> Value {
        serde_json::json!({"q": "abc"})
    }

    fn cut_delta() -> AgentEvent {
        tc_delta("b_1", Some("lookup"), r#"{"q": "ab"#)
    }

    /// The parsed arguments of the call `id` in the client, and its START frames.
    fn call_of<'a>(frames: &'a [Value], id: &str) -> (Value, Vec<&'a Value>) {
        assert_tool_call_nesting(frames);
        let calls = client_state(frames).1;
        let call = calls.iter().find(|call| call.0 == id).unwrap();
        let args = serde_json::from_str(&call.2)
            .unwrap_or_else(|e| panic!("{e}: {:?} in {frames:?}", call.2));
        let starts = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_START" && f["toolCallId"] == id)
            .collect();
        (args, starts)
    }

    #[test]
    fn an_open_cut_call_is_completed() {
        let frames = run_mapper(mapper(), &[cut_delta(), lookup_item("b_1", &abc())]);
        let (args, starts) = call_of(&frames, "b_1");
        assert_eq!(args, abc());
        assert_eq!(starts.len(), 1);
    }

    #[test]
    fn a_closed_cut_call_is_completed() {
        let frames = run_mapper(
            mapper(),
            &[d("go"), cut_delta(), d("hi"), lookup_item("b_1", &abc())],
        );
        let (args, starts) = call_of(&frames, "b_1");
        assert_eq!(args, abc());
        assert_eq!(starts.len(), 2, "{frames:?}");
        assert_eq!(starts[0], starts[1], "same id, name and parent");
        assert_eq!(starts[0]["parentMessageId"], message_starts(&frames)[0]);
    }

    #[test]
    fn a_buffered_cut_call_uses_the_item() {
        let frames = run_mapper(
            mapper(),
            &[
                tc_delta("c", Some("other"), "{"),
                cut_delta(),
                lookup_item("b_1", &abc()),
            ],
        );
        let (args, starts) = call_of(&frames, "b_1");
        assert_eq!(args, abc());
        assert_eq!(starts.len(), 1);
    }

    /// The args of the call `b_1` that waits behind the open call `c`.
    fn buffered_args(mapper: Checked, sent: &str, item: &Value) -> String {
        let events = [
            tc_delta("c", Some("other"), "{}"),
            tc_delta("b_1", Some("lookup"), sent),
            lookup_item("b_1", item),
        ];
        let frames = run_mapper(mapper, &events);
        assert_tool_call_nesting(&frames);
        let calls = client_state(&frames).1;
        assert_eq!(calls.len(), 2, "{frames:?}");
        calls[1].2.clone()
    }

    /// The cut number `1e` has no tail that gives `1000.0`. Nothing of the call went
    /// out, so the item can replace the args.
    #[test]
    fn a_buffered_call_with_no_tail_uses_the_item() {
        let item = serde_json::json!({"n": 1000.0});
        let sent = r#"{"n":1e"#;
        assert_eq!(buffered_args(mapper(), sent, &item), r#"{"n":1000.0}"#);
    }

    #[test]
    fn a_buffered_call_with_complete_args_keeps_them() {
        let sent = r#"{"q": "other"}"#;
        assert_eq!(buffered_args(mapper(), sent, &abc()), sent);
    }

    #[test]
    fn a_closed_call_with_a_buffered_part_is_completed() {
        let frames = run_mapper(
            mapper(),
            &[
                tc_delta("b_1", Some("lookup"), r#"{"q":"#),
                d("x"),
                tc_delta("c", Some("other"), "{"),
                tc_delta("b_1", None, r#" "ab"#),
                lookup_item("b_1", &abc()),
            ],
        );
        let (args, starts) = call_of(&frames, "b_1");
        assert_eq!(args, abc());
        assert_eq!(starts.len(), 2, "{frames:?}");
    }

    #[test]
    fn a_cut_call_with_an_alias_is_completed() {
        let frames = run_mapper(
            mapper(),
            &[
                tc_delta("b_1", Some("lookup"), r#"{"q":"abc"}"#),
                lookup_item("b_1", &abc()),
                cut_delta(),
                lookup_item("b_1", &abc()),
            ],
        );
        assert_eq!(call_of(&frames, "b_1").0, abc());
        assert_eq!(call_of(&frames, "b_1-2").0, abc());
    }

    #[test]
    fn a_cut_escape_is_completed() {
        let args = serde_json::json!({"q": "a😀"});
        let frames = run_mapper(
            mapper(),
            &[
                tc_delta("b_1", Some("lookup"), r#"{"q":"a\ud83d"#),
                lookup_item("b_1", &args),
            ],
        );
        assert_eq!(call_of(&frames, "b_1").0, args);
    }

    /// The calls of the client, as `(id, name, arguments)`.
    fn assert_calls(events: &[AgentEvent], want: &[(&str, &str, &str)]) {
        let calls = client_state(&run_mapper(mapper(), events)).1;
        let calls: Vec<(&str, &str, &str)> = calls
            .iter()
            .map(|(id, name, args)| (id.as_str(), name.as_str(), args.as_str()))
            .collect();
        assert_eq!(calls, want);
    }

    /// Two streams of a merge with no markers use the id `call_0`.
    fn two_branches(second_name: &str) -> Vec<AgentEvent> {
        vec![
            tc_delta("call_0", Some("search"), r#"{"q":"x"}"#),
            d("hi"),
            tc_delta("call_0", Some(second_name), ""),
            AgentEvent::ToolCallItem {
                item: Item::ToolCall {
                    call_id: "call_0".to_owned(),
                    name: "search".to_owned(),
                    args: serde_json::json!({"q": "x"}),
                },
            },
        ]
    }

    #[test]
    fn one_id_in_two_branches_gets_no_completion() {
        assert_calls(
            &two_branches("pay"),
            &[
                ("call_0", "search", r#"{"q":"x"}"#),
                ("call_0-2", "pay", ""),
            ],
        );
    }

    /// Only the replaced occurrence tells these two branches apart.
    #[test]
    fn one_name_and_id_in_two_branches_gets_no_completion() {
        assert_calls(
            &two_branches("search"),
            &[
                ("call_0", "search", r#"{"q":"x"}"#),
                ("call_0-2", "search", ""),
            ],
        );
    }

    #[test]
    fn a_different_name_gets_no_completion() {
        let item = AgentEvent::ToolCallItem {
            item: Item::ToolCall {
                call_id: "b_1".to_owned(),
                name: "other".to_owned(),
                args: abc(),
            },
        };
        assert_calls(&[cut_delta(), item], &[("b_1", "lookup", r#"{"q": "ab"#)]);
    }

    /// The mapper does not know if the run was cut.
    #[test]
    fn only_the_missing_args_go_out() {
        let frames = run_mapper(mapper(), &[cut_delta(), lookup_item("b_1", &abc())]);
        assert_eq!(
            kinds_of(&frames),
            [
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END"
            ]
        );
        assert_eq!(frames[1]["delta"], r#"{"q": "ab"#);
        assert_eq!(frames[2]["delta"], r#"c"}"#);
    }

    /// A provider can send a blank text for a call with no arguments. The frames are the
    /// same for an open, a closed and a buffered call.
    #[test]
    fn a_blank_call_with_empty_args_is_complete() {
        let empty = serde_json::json!({});
        let blank = tc_delta("b_1", Some("lookup"), "");
        assert_calls(
            &[blank.clone(), lookup_item("b_1", &empty)],
            &[("b_1", "lookup", "")],
        );
        let events = [blank, d("x"), lookup_item("b_1", &empty)];
        let frames = run_mapper(mapper(), &events);
        assert_eq!(call_starts(&frames), ["b_1"]);
        assert_eq!(client_state(&frames).1[0].2, "");
        assert_eq!(buffered_args(mapper(), "", &empty), "");
        assert_eq!(buffered_args(mapper(), "", &abc()), r#"{"q":"abc"}"#);
    }

    // Branches (SMA-1135).

    /// The marker of a path. `a/b` is the path `["a", "b"]`, and the empty string is
    /// the run itself.
    fn at(path: &str) -> AgentEvent {
        AgentEvent::BranchChanged {
            path: path
                .split('/')
                .filter(|key| !key.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    /// The `subagentRunId` of a frame.
    fn tag(frame: &Value) -> Owner {
        frame
            .get("subagentRunId")
            .map(|tag| tag.as_str().unwrap().to_owned())
    }

    /// The tag of each frame of type `kind`, in frame order.
    fn tags_of(frames: &[Value], kind: &str) -> Vec<Owner> {
        frames
            .iter()
            .filter(|f| f["type"] == kind)
            .map(tag)
            .collect()
    }

    #[test]
    fn interleaved_branches_give_two_messages() {
        let events = [
            at("a"),
            d("Hel"),
            at("b"),
            d("Wor"),
            at("a"),
            d("lo"),
            at("b"),
            d("ld"),
            at("a"),
            u(),
            m("Hello", None),
            at("b"),
            u(),
            m("World", None),
            at(""),
            completed(),
        ];
        let frames = run_mapper(mapper(), &events);
        assert_eq!(texts(&frames), ["Hello", "World"]);
        let tags = tags_of(&frames, "TEXT_MESSAGE_START");
        assert_eq!(tags.len(), 2, "no second start: {frames:?}");
        assert!(tags.iter().all(Option::is_some), "{frames:?}");
        assert_ne!(tags[0], tags[1]);
    }

    #[test]
    fn a_cut_branch_message_continues_its_message() {
        let events = [
            at("a"),
            d("Hel"),
            at("b"),
            d("Wor"),
            at("a"),
            u(),
            m("Hello", None),
            at("b"),
            u(),
            m("World", None),
        ];
        let frames = run_mapper(mapper(), &events);
        assert_eq!(texts(&frames), ["Hello", "World"]);
        assert_eq!(message_starts(&frames).len(), 2, "{frames:?}");
    }

    /// A thought or a call can divide the text of one response into two messages. The
    /// rest follows the text that went out last, also when an empty delta opened a
    /// message after it.
    #[test]
    fn the_rest_continues_the_last_message_with_text() {
        let think = || AgentEvent::ReasoningDelta {
            text: "hm".to_owned(),
        };
        let events = [
            d("Wo"),
            think(),
            d("r"),
            think(),
            d(""),
            u(),
            m("World", None),
        ];
        let frames = run_mapper(mapper(), &events);
        assert_eq!(texts(&frames), ["Wo", "rld", ""]);
    }

    #[test]
    fn one_provider_id_in_two_branches() {
        let events = [
            at("a"),
            tc_delta("x", Some("lookup"), r#"{"q":"#),
            at("b"),
            tc_delta("x", Some("lookup"), r#"{"q":"#),
            at("a"),
            tc_delta("x", None, r#""abc"}"#),
            at("b"),
            tc_delta("x", None, r#""d"#),
            at("a"),
            lookup_item("x", &abc()),
            at("b"),
            lookup_item("x", &serde_json::json!({"q": "def"})),
            at("a"),
            tc_result("x", "ra"),
            at("b"),
            tc_result("x", "rb"),
            at(""),
            completed(),
        ];
        let frames = run_mapper(mapper(), &events);
        let calls: Vec<(String, Value)> = client_state(&frames)
            .1
            .into_iter()
            .map(|(id, _, args)| (id, serde_json::from_str(&args).unwrap()))
            .collect();
        assert_eq!(
            calls,
            [
                ("x".to_owned(), abc()),
                ("x-2".to_owned(), serde_json::json!({"q": "def"})),
            ]
        );
        let results: Vec<(&str, &str)> = frames
            .iter()
            .filter(|f| f["type"] == "TOOL_CALL_RESULT")
            .map(|f| {
                (
                    f["toolCallId"].as_str().unwrap(),
                    f["content"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(results, [("x", "ra"), ("x-2", "rb")]);
        assert_eq!(
            tags_of(&frames, "TOOL_CALL_START"),
            tags_of(&frames, "TOOL_CALL_RESULT")
        );
    }

    /// An event at a path ends the branches below it. A marker alone does not.
    #[test]
    fn a_loop_gives_a_new_run_id() {
        let events = [
            at("a/x"),
            d("one"),
            at(""),
            at("a/x"),
            m("one", None),
            at("a"),
            updated("a"),
            at("a/x"),
            d("two"),
            at("b"),
            d("three"),
            at("a/x"),
            m("two", None),
        ];
        let frames = run_mapper(mapper(), &events);
        assert_eq!(texts(&frames), ["one", "two", "three"]);
        let contents = tags_of(&frames, "TEXT_MESSAGE_CONTENT");
        let ends = tags_of(&frames, "TEXT_MESSAGE_END");
        assert_eq!(
            ends,
            [&contents[0], &contents[1], &contents[2]].map(Clone::clone)
        );
        let unique: HashSet<&Owner> = contents.iter().collect();
        assert_eq!(unique.len(), 3, "{frames:?}");
    }

    /// An event at a path closes the open items below it before its own frames, in the
    /// order in which the branches came.
    #[test]
    fn an_event_at_a_path_closes_the_branches_below_it() {
        let events = [
            at("p/b"),
            turn(1),
            d("x"),
            at("p/a"),
            tc_delta("c", Some("lookup"), "{}"),
            tc_delta("e", Some("lookup"), "{}"),
            at("q"),
            d("y"),
        ];
        let mut mapper = mapper();
        let opened: Vec<Value> = events.iter().flat_map(|e| mapper.push(e)).collect();
        let b = tag(&opened[0]);
        let a = tags_of(&opened, "TOOL_CALL_START")[0].clone();
        mapper.push(&at("p"));
        let frames = mapper.push(&updated("next"));
        assert_eq!(
            kinds_of(&frames),
            [
                "TEXT_MESSAGE_END",
                "STEP_FINISHED",
                "TOOL_CALL_END",
                "TOOL_CALL_START",
                "TOOL_CALL_ARGS",
                "TOOL_CALL_END",
                "CUSTOM",
            ]
        );
        assert!(frames[..2].iter().all(|f| tag(f) == b), "{frames:?}");
        assert!(frames[2..6].iter().all(|f| tag(f) == a), "{frames:?}");
        assert!(![None, a, b].contains(&tag(&frames[6])), "{frames:?}");
        // The branch `q` is not below `p`, so its message is still open.
        mapper.push(&at("q"));
        assert_eq!(kinds_of(&mapper.push(&d("z"))), ["TEXT_MESSAGE_CONTENT"]);
    }

    #[test]
    fn the_root_has_no_tag() {
        let frames = run_mapper(mapper(), &full_run());
        assert!(
            frames.iter().all(|f| f.get("subagentRunId").is_none()),
            "{frames:?}"
        );
    }

    /// A cut stream ends at the path of a branch.
    #[test]
    fn a_cut_in_a_branch_closes_everything() {
        let open = [
            turn(1),
            at("a"),
            turn(1),
            d("Hel"),
            at("b"),
            tc_delta("x", Some("lookup"), "{}"),
        ];
        let closing = [
            "STEP_FINISHED",
            "TEXT_MESSAGE_END",
            "STEP_FINISHED",
            "TOOL_CALL_END",
        ];
        type End = fn(&mut Checked) -> Vec<Value>;
        let ends: [(&str, End); 6] = [
            ("RUN_ERROR", |m| {
                m.push(&AgentEvent::RunFailed {
                    error: "cut".to_owned(),
                })
            }),
            ("RUN_ERROR", Checked::finish),
            ("RUN_ERROR", |m| m.failed("CODE", "text")),
            ("RUN_FINISHED", |m| m.interrupted(Vec::new())),
            ("RUN_FINISHED", |m| m.push(&completed())),
            ("RUN_FINISHED", |m| {
                m.push(&AgentEvent::RunStopped {
                    reason: "host".to_owned(),
                    usage: TokenUsage::default(),
                })
            }),
        ];
        for (last, end) in ends {
            let mut mapper = mapper();
            for e in &open {
                mapper.push(e);
            }
            let frames = end(&mut mapper);
            assert_eq!(kinds_of(&frames)[..4], closing, "{frames:?}");
            let tags: Vec<Owner> = frames[..4].iter().map(tag).collect();
            assert_eq!(tags[0], None);
            assert!(tags[1].is_some() && tags[1] == tags[2], "{frames:?}");
            assert!(tags[3].is_some() && tags[3] != tags[1], "{frames:?}");
            assert_eq!(frames.last().unwrap()["type"], last);
            assert!(frames[4..].iter().all(|f| tag(f).is_none()), "{frames:?}");
            assert!(mapper.finish().is_empty());
        }
    }

    #[test]
    fn an_approval_in_a_branch_names_its_call() {
        let approval = AgentEvent::ApprovalRequested {
            call_id: "x".to_owned(),
            tool: "pay".to_owned(),
            args: serde_json::json!({}),
        };
        let events = [
            at("a"),
            tc_item("x", "pay"),
            at("b"),
            tc_item("x", "pay"),
            at("a"),
            approval.clone(),
            at("b"),
            approval,
        ];
        let frames = run_mapper(mapper(), &events);
        let of = |kind: &str, id: fn(&Value) -> &Value| -> Vec<(Owner, Value)> {
            frames
                .iter()
                .filter(|f| f["type"] == kind)
                .map(|f| (tag(f), id(f).clone()))
                .collect()
        };
        let approvals = of("CUSTOM", |f| &f["value"]["tool_call_id"]);
        assert_eq!(approvals, of("TOOL_CALL_START", |f| &f["toolCallId"]));
        assert_eq!(approvals[0].1, "x");
        assert_eq!(approvals[1].1, "x-2");
        assert!(approvals.iter().all(|(owner, _)| owner.is_some()));
    }

    /// The transport asks for the id of a deferred call. The present branch has
    /// priority, and then the branch that came first.
    #[test]
    fn a_call_id_is_searched_in_the_present_branch_first() {
        let mut mapper = mapper();
        for e in [
            at("a"),
            tc_item("x", "pay"),
            at("b"),
            tc_item("x", "pay"),
            tc_item("y", "pay"),
        ] {
            mapper.push(&e);
        }
        assert_eq!(mapper.mapper.agui_id_of("x"), "x-2");
        assert_eq!(mapper.mapper.agui_id_of("z"), "z");
        mapper.push(&at("a"));
        assert_eq!(mapper.mapper.agui_id_of("x"), "x");
        assert_eq!(mapper.mapper.agui_id_of("y"), "y");
        mapper.push(&at(""));
        assert_eq!(mapper.mapper.agui_id_of("x"), "x");
    }

    #[test]
    fn only_an_answer_that_repeats_no_branch_gives_a_message() {
        let sink = [d("hi"), u(), m("hi", Some("sink"))];
        let mut mapper_ = mapper();
        mapper_.push(&at("sink"));
        for e in &sink {
            mapper_.push(e);
        }
        mapper_.push(&at(""));
        assert!(mapper_.push(&m("hi", Some("graph"))).is_empty());

        let answer = r#"{"a":"hi","b":"yo"}"#;
        let mut mapper = mapper();
        for e in [
            at("a"),
            d("hi"),
            u(),
            m("hi", Some("a")),
            at("b"),
            u(),
            m("yo", Some("b")),
            at(""),
        ] {
            mapper.push(&e);
        }
        let frames = mapper.push(&m(answer, Some("par")));
        assert_eq!(
            kinds_of(&frames),
            [
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END"
            ]
        );
        assert_eq!(frames[1]["delta"], answer);
        assert!(frames.iter().all(|f| tag(f).is_none()), "{frames:?}");
    }

    #[test]
    fn an_object_with_the_text_of_a_sibling_is_a_message() {
        let object = r#"{"status":"ok"}"#;
        let events = [
            at("a"),
            d("ok"),
            u(),
            m("ok", Some("a")),
            at("b"),
            m(object, Some("b")),
        ];
        assert_eq!(texts(&run_mapper(mapper(), &events)), ["ok", object]);
    }

    /// The wrapper agent `w` has a branch, but only its sibling said the same text.
    #[test]
    fn an_own_text_of_a_wrapper_with_the_text_of_a_sibling_is_a_message() {
        let events = [
            at("a"),
            d("ok"),
            u(),
            m("ok", Some("a")),
            at("w/c"),
            d("draft"),
            u(),
            m("draft", Some("c")),
            at("w"),
            m("ok", Some("w")),
        ];
        assert_eq!(texts(&run_mapper(mapper(), &events)), ["ok", "draft", "ok"]);
    }

    /// The branches say the same in each round, and each round has an answer.
    #[test]
    fn equal_answers_of_a_loop_both_come_out() {
        let answer = r#"{"a":"ok","b":"ok"}"#;
        let round = [
            at("a"),
            d("ok"),
            u(),
            m("ok", Some("a")),
            at("b"),
            d("ok"),
            u(),
            m("ok", Some("b")),
            at(""),
            m(answer, Some("par")),
        ];
        let frames = run_mapper(mapper(), &[round.clone(), round].concat());
        assert_eq!(texts(&frames), ["ok", "ok", answer, "ok", "ok", answer]);
    }

    #[test]
    fn a_graph_in_a_loop_adds_nothing_to_its_sink() {
        let round = [
            at("sink"),
            d("ok"),
            u(),
            m("ok", Some("sink")),
            at(""),
            m("ok", Some("graph")),
        ];
        let frames = run_mapper(mapper(), &[round.clone(), round].concat());
        assert_eq!(texts(&frames), ["ok", "ok"]);
    }

    /// The frames of a branch are the same when a sibling runs at the same time.
    #[test]
    fn a_branch_does_not_change_the_frames_of_its_sibling() {
        let branch = |id: &str| {
            vec![
                turn(1),
                AgentEvent::ReasoningDelta {
                    text: "hm".to_owned(),
                },
                d("I "),
                d("search"),
                tc_delta(id, Some("lookup"), r#"{"q":"#),
                tc_delta(id, None, r#""ab"#),
                u(),
                m("I search it", None),
                lookup_item(id, &abc()),
                tc_result(id, "found"),
                turn(2),
                d("Do"),
                u(),
                m("Done", None),
            ]
        };
        // The random ids and the numbers of the messages differ.
        let shape = |frames: &[Value], owner: &Owner| -> Vec<Value> {
            frames
                .iter()
                .filter(|f| tag(f) == *owner)
                .cloned()
                .map(|mut f| {
                    let object = f.as_object_mut().unwrap();
                    for key in ["messageId", "parentMessageId", "subagentRunId"] {
                        object.remove(key);
                    }
                    f
                })
                .collect()
        };
        let mut alone = vec![at("a")];
        alone.extend(branch("1"));
        alone.extend([at(""), completed()]);
        let alone = run_mapper(mapper(), &alone);
        let want = shape(&alone, &tag(&alone[0]));

        // A bit of the pattern selects the branch of the next event.
        for pattern in [0x5555_5555_u32, 0x3333_3333, 0x9d2c_5681, 0xefc6_0000] {
            let mut left: Vec<AgentEvent> = branch("1");
            let mut right: Vec<AgentEvent> = branch("2");
            left.reverse();
            right.reverse();
            let mut events = Vec::new();
            for bit in 0.. {
                let first = pattern >> (bit % 32) & 1 == 1;
                let (key, queue) = if first {
                    ("a", &mut left)
                } else {
                    ("b", &mut right)
                };
                if let Some(event) = queue.pop() {
                    events.extend([at(key), event]);
                }
                if left.is_empty() && right.is_empty() {
                    break;
                }
            }
            events.extend([at(""), completed()]);
            let frames = run_mapper(mapper(), &events);
            let call = frames
                .iter()
                .find(|f| f["type"] == "TOOL_CALL_START" && f["toolCallId"] == "1")
                .unwrap();
            assert_eq!(shape(&frames, &tag(call)), want, "{pattern:x}");
            assert_eq!(texts(&frames).len(), 4, "{frames:?}");
        }
    }
}
