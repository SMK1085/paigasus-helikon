# SMA-1131 Partial Deltas Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A2A and AG-UI clients get the full text and the full tool arguments of each finished item, once, also when a cancel or a timeout cut the deltas.

**Architecture:** A crate-private `DeltaLedger` matches the streamed deltas to each finished message, and a `CutSignal` says if deltas can be missing. The A2A driver and the AG-UI `EventMapper` both use it. A `json_tail` function completes cut tool arguments. The A2A stream waits for the driver before it ends.

**Tech Stack:** Rust 1.95, tokio, axum, serde_json. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-30-sma-1131-partial-deltas-design.md`

## Global Constraints

- Production code changes only in `crates/paigasus-helikon-runtime-agentcore`. No change in `core`, no public API change, no hand version bump.
- Each new item is `pub(crate)` or private. Doc comments on each item, in ASD-STE100 Simplified Technical English (short sentences, active voice, no idiom).
- Each `tracing` macro has a `target:`: `paigasus::runtime_agentcore::a2a` or `paigasus::runtime_agentcore::agui`. No log holds message text or tool arguments.
- Tests use the personal finance domain or neutral words.
- Existing tests stay green with no change to their assertions. If one fails, stop and report it.
- Commit format: `<type>(runtime-agentcore): SMA-1131 <lowercase text>`. Stage explicit paths, never `git add -A`. End each message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Run cargo in the foreground. Do not end before each command has its result. Do not run `git checkout`, `git switch`, `git reset`, `git stash` or a push.
- `CR=crates/paigasus-helikon-runtime-agentcore`. Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-runtime-agentcore --all-features --all-targets -- -D warnings`.

## Review Focus

- `RunConfig::timeout` is `Duration::MAX`: no panic, and the run counts as not cut until the token fires (Task 1).
- The driver of a cancelled task hangs: the live A2A stream still ends, after 10 seconds (Task 4).
- An AG-UI WebSocket client sends a new message during a run: the flush of the old run goes through the old mapper with a fired token, so its text is complete (Task 5).
- A cut occurs inside an escape or a surrogate pair of a tool argument: the client can parse the arguments (Tasks 2 and 5).
- A normal A2A run ends: the last frame has `final: true` each time, also when the store is slow (Task 4).

## File Structure

| File | Responsibility |
| --- | --- |
| Create `$CR/src/delta_ledger.rs` | `CutSignal`, `DeltaLedger`, `Finished` |
| Create `$CR/src/agui/json_tail.rs` | `json_tail` |
| Modify `$CR/src/lib.rs`, `$CR/src/agui/mod.rs` | module declarations |
| Modify `$CR/src/a2a/rpc.rs`, `$CR/src/a2a/cancel.rs` | driver, live stream end |
| Modify `$CR/src/agui/map.rs`, `sse.rs`, `ws.rs` | mapper, and the cut signal of each run |
| Create `$CR/tests/partial_deltas.rs` | runs with `ParallelAgent` and `GraphAgent` |
| Modify README, CHANGELOGs, `docs/book/src/concepts/runtimes.md` | documents |

---

### Task 1: `CutSignal` and `DeltaLedger`

**Files:** Create `$CR/src/delta_ledger.rs`. Modify `$CR/src/lib.rs` (`#[cfg(any(feature = "a2a", feature = "ag-ui"))] mod delta_ledger;`). Tests in the same file.

**Interfaces — Produces:**

```rust
/// Says if a run can have skipped deltas.
#[derive(Debug, Clone)]
pub(crate) struct CutSignal { cancel: Option<CancellationToken>, deadline: Option<tokio::time::Instant> }
impl CutSignal {
    /// Call this before `run_streamed`. The deadline is now + `timeout` (`checked_add`; none on overflow).
    pub(crate) fn new(cancel: CancellationToken, timeout: Option<Duration>) -> Self;
    pub(crate) fn never() -> Self;
    pub(crate) fn may_be_cut(&self) -> bool; // token fired, or now >= deadline
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finished {
    Complete,
    /// The text from byte `from` did not go out. `tag` names a message that holds only this text.
    Rest { from: usize, tag: Option<u32> },
    /// A workflow agent repeats finished texts as a JSON object.
    Summary,
}

pub(crate) struct DeltaLedger { /* private */ }
impl DeltaLedger {
    pub(crate) fn new(cut: CutSignal) -> Self;
    pub(crate) fn may_be_cut(&self) -> bool;
    /// True after the first `push` with text.
    pub(crate) fn streamed(&self) -> bool;
    /// Record a `TokenDelta` that went out in message `tag`. Ignores an empty text.
    pub(crate) fn push(&mut self, text: &str, tag: u32);
    /// Record text of an item that went out in message `tag`.
    pub(crate) fn appended(&mut self, tag: u32, len: usize);
    /// Match a finished message with text. The caller skips messages with no text.
    pub(crate) fn finish(&mut self, text: &str, agent: Option<&str>) -> Finished;
    /// Call this after each event of the run, also after a `MessageOutput`.
    pub(crate) fn note(&mut self, ev: &AgentEvent);
}
```

`note` keeps two facts: "the last event was a `ModelUsage`", and "an `AgentUpdated` came since the last finished message". `finish` applies the three rules of the spec in order, and then stores the text and the agent of the message.

In rule 1, the ledger runs the matching, removes the matched deltas (full or partial match) and gives `Complete`.

- [ ] **Step 1: Write the failing tests.** Use helpers `cut()` (a `CutSignal` with a fired token), `never()`, `usage(&mut ledger)` (a `note` with `ModelUsage`), and `feed(&mut ledger, &[(&str, u32)])`. "Cut" below means a ledger with `cut()`.

| Test | Input | Assertion |
| --- | --- | --- |
| `interleaved_messages_are_complete` | cut; Hel, Wor, lo, ld (tag 0) | `finish("Hello")` and `finish("World")` give `Complete` |
| `a_cut_message_gives_the_rest` | cut; Wor (tag 3) | `finish("World")` = `Rest{from:3, tag:Some(3)}` |
| `a_sibling_text_does_not_count` | cut; Hel | `finish("World")` = `Rest{from:0, tag:None}` |
| `a_mixed_message_has_no_tag` | cut; Hel, Wor (tag 0) | `finish("World")` = `Rest{from:3, tag:None}` |
| `matching_is_not_greedy` | cut; `" a"`, `" an"`, `" apple"` | `finish(" an apple")` = `Complete` |
| `one_delta_matches_once` | cut; `a` | `finish("aa")` = `Rest{from:1, ..}` |
| `three_branches` | cut; A1 B1 C1 A2 B2 C2 with different words | each `finish` = `Complete` |
| `a_partial_match_leaves_the_deltas_for_the_sibling` | cut; `The`, ` dog` | `finish("The cat")` = `Rest{from:3, ..}`, then `finish("The dog")` = `Complete` |
| `a_marked_delta_serves_no_second_partial_match` | cut; `The` | `finish("The account has five entries.")` = `Rest{from:3, ..}`, then `finish("The balance is 42.")` = `Rest{from:0, tag:None}` |
| `a_cut_json_object_stays_whole` | cut; `{"` | `finish("{\"x\":1}")` gives `from` 2, then `finish("{\"a\":\"b\"}")` gives `from` 0 |
| `multi_byte_text` | cut; `Grö`, `ße` | `finish("Größe 5")` = `Rest{from:"Größe".len(), ..}` |
| `offset_zero_stays_reachable` | cut; 70 times `-`, then 70 dashes and `x` in one delta | `finish(70 dashes + "x")` = `Complete` |
| `a_model_message_is_complete_with_no_cut` | never; `See`,` the`,`In`,` the`,` log`,` end` | with `usage` before each: `See the log` and `In the end` give `Complete` |
| `a_runner_with_no_deltas_gives_the_full_text` | never; nothing pushed; `usage` | `finish("hi")` = `Rest{from:0, tag:None}` |
| `usage_must_come_directly_before` | never; `x`; `usage`; `note(TurnStarted)` | `finish("hi")` = `Rest{from:0, ..}` |
| `a_graph_repeats_its_sink_once` | never; `hi` | `usage`, `finish("hi", Some("sink"))`, `note(MessageOutput)`, `finish("hi", Some("graph"))`: both `Complete` |
| `equal_texts_of_a_sequence_both_come_out` | never; no deltas | `finish("hi", Some("a"))`, `note(AgentUpdated)`, `finish("hi", Some("b"))`: both `Rest{from:0,..}` |
| `equal_texts_of_one_agent_both_come_out` | never; no deltas | two times `finish("hi", Some("a"))`: both `Rest{from:0,..}` |
| `a_json_object_of_finished_texts_is_a_summary` | finish `Hello` (a) and `World` (b) | `finish("{\"a\":\"Hello\",\"b\":\"World\",\"c\":\"\"}", Some("par"))` = `Summary`; with one other value: not `Summary`; `{}`: not `Summary` |
| `appended_text_makes_a_message_mixed` | cut; `Wor` (tag 1), `appended(1, 2)` | `finish("World")` gives `tag: None` |
| `an_equal_sibling_delta_counts_as_sent` | cut; `See`, ` in`, ` the` | `finish("See in the log")` gives `from` 10 (the documented limit) |

`CutSignal` tests with `#[tokio::test(start_paused = true)]`: a fired token; a deadline before and after `tokio::time::advance`; `Duration::MAX` gives no panic and false; `never()` is false.

Randomized test `random_streams_with_no_cut_are_complete`: a small linear congruential generator with a fixed seed, 2000 rounds. Each round: 2 to 4 texts of 1 to 12 words from `["the", "a", "an", ",", "log", "in"]` joined with spaces, split at random character boundaries, a random merge of the streams, and each message finished (with `usage`) at a random point after its last delta. Assert `Complete` for each. Run the same rounds with `cut()` and a random number of dropped trailing deltas for each text. Assert no panic and `text.is_char_boundary(from)`.

- [ ] **Step 2: Run them.** `cargo test -p paigasus-helikon-runtime-agentcore --all-features --lib delta_ledger`. Expected: a compile error, then failures.

- [ ] **Step 3: Implement.** The matching:

```rust
/// One step of a path: the delta, and the node before it. Nodes never change.
struct Node { delta: usize, prev: Option<usize> }

/// The longest prefix of `text` that is a subsequence of the deltas.
/// `marked` deltas are in the walk only if `with_marked` is true.
fn longest_prefix(&self, text: &str, with_marked: bool) -> (usize, Vec<usize>) {
    let mut nodes: Vec<Node> = Vec::new();
    // Offset -> its last node. Offset 0 has none.
    let mut reach: BTreeMap<usize, Option<usize>> = BTreeMap::from([(0, None)]);
    for (i, d) in self.deltas.iter().enumerate() {
        if d.marked && !with_marked { continue; }
        // Read the offsets of the step before, then write.
        let steps: Vec<(usize, Option<usize>)> = reach.iter()
            .filter(|(at, _)| text[**at..].starts_with(d.text.as_str()))
            .map(|(at, node)| (*at + d.text.len(), *node)).collect();
        for (to, prev) in steps {
            nodes.push(Node { delta: i, prev });
            reach.insert(to, Some(nodes.len() - 1));
        }
        // Keep offset 0 and the furthest `MAX_OFFSETS` (64).
        while reach.len() > MAX_OFFSETS + 1 {
            let nearest = *reach.keys().nth(1).expect("more than one offset");
            reach.remove(&nearest);
        }
    }
    // The furthest offset, and its path from the last node to the first.
}
```

`finish` calls it first with the marked deltas. If the result is the full text, the match is full. Else it calls it again without them, and marks the deltas of that partial match. Skip the first call's result when no delta is marked. `tag`: all deltas of the partial match have one tag, and the byte count of that tag equals the matched length. The byte count of a tag grows in `push` and `appended`.

Until Task 5, put `#[allow(dead_code)]` on the module declaration, with the comment `// Task 5 of SMA-1131 removes this.`

- [ ] **Step 4: Run the tests.** Same command. Expected: all pass.
- [ ] **Step 5: Commit.** `feat(runtime-agentcore): ...` would give a wrong changelog entry, so use `fix(runtime-agentcore): SMA-1131 add the ledger that matches deltas to messages`.

---

### Task 2: `json_tail`

**Files:** Create `$CR/src/agui/json_tail.rs`. Modify `$CR/src/agui/mod.rs`. Tests in the same file.

**Interfaces — Produces:** `pub(crate) fn json_tail(sent: &str, args: &Value) -> Option<String>`

- [ ] **Step 1: Write the failing tests.**

`each_cut_point_gives_the_value`: for each value below, for the three forms compact (`to_string`), spaced (a test writer with a space after `:` and `,` and a line break after `{`), and reversed key order, and for each char boundary `i` of the text: let `sent = &text[..i]`. If `sent` parses as JSON, assert `None`. If `sent` is blank and the value is `{}`, assert `None`. Else assert that `sent + tail` parses to the value.

Values: `{}`, `[]`, `{"q":"abc"}`, `{"a":1,"ab":2,"b":[1,2,{"c":null}]}`, `{"t":true,"f":false,"n":null}`, `{"x":-12.5,"y":0,"z":123456789}`, `{"s":"line\n\"q\" \\ tab\t é 😀"}`, `{"ключ":"значение"}`, `[[],{},[{}],""]`.

Also a hand-written `\u` form: `{"s":"\u00e9\ud83d\ude00"}` for the value `{"s":"é😀"}`, cut at each boundary, with upper-case and lower-case hex.

Single tests: contradiction `{"q":"x` with `{"q":"abc"}` gives `None`; duplicate key `{"a":1,"a":` with `{"a":2}` gives no panic, and `None` or a tail that parses to the value; `{"x":1e` with `{"x":1000.0}` gives `None`; `1` with `12` gives `None`; a complete but different text gives `None`; blank text with `{"q":1}` gives `{"q":1}`; trailing garbage `{"q":1}}` gives `None`.

- [ ] **Step 2: Run them.** `cargo test -p paigasus-helikon-runtime-agentcore --all-features --lib json_tail`. Expected: fail.

- [ ] **Step 3: Implement.** A recursive walk over a byte cursor. Each step returns "the text ended here, and this is the tail" or "go on". Rules:

- Object: after `{`, read keys. A complete key must be a key of the value that was not seen. A cut key takes the first unseen key that starts with the decoded part. At the end of the text: finish the open part, add the unseen keys in compact form with commas, then `}`. After a comma at the end of the text, add no second comma.
- Array: the same by index.
- String: decode `sent` char by char against the expected string. At the end of the text, give the rest of the expected string as the inner part of `serde_json::to_string`, then `"`. For a cut escape: after `\`, give the rest of the standard escape of the next char, or `uXXXX`; after `\u` and 0 to 3 hex digits, check them against the UTF-16 unit without regard to case and give the missing digits. For a surrogate pair, continue with `\uXXXX` of the second unit.
- Number and literal: the text up to the next delimiter. At the end of the text, it must be a prefix of the compact form, and the tail is the rest of that form.
- Any difference gives `None`. The last step parses `sent + tail` and compares it with `args`.

Limit the depth with the depth of `args`, which `serde_json` already bounds.

- [ ] **Step 4: Run the tests.** Expected: pass.
- [ ] **Step 5: Commit.** `fix(runtime-agentcore): SMA-1131 complete cut json arguments`

---

### Task 3: A2A driver

**Files:** Modify `$CR/src/a2a/rpc.rs` (`start_run`, `drive`, module docs, tests).

**Interfaces — Consumes:** `CutSignal::new`, `DeltaLedger::{new, push, finish, note, streamed}`, `Finished` (Task 1).

- [ ] **Step 1: Write the failing tests** in the `tests` module of `rpc.rs`. Add a `ScriptAgent { events: Vec<AgentEvent>, cancel_at: Option<usize> }` that fires `ctx.cancel()` before it yields event `cancel_at`. It uses a custom `Agent`, and the runner adds its own end event. A helper `stream_and_artifact(agent) -> (String, String)` returns the joined text of the `artifact-update` frames and the text of the stored artifact (`tasks/get`).

| Test | Script | Both texts |
| --- | --- | --- |
| `a_cut_message_comes_out_in_full` | `d(Wor)`, cancel, `u m(World)` | `World` |
| `a_waiting_message_comes_out_after_sibling_deltas` | `d(Hel)`, cancel, `u m(World)` | `HelWorld` |
| `interleaved_deltas_do_not_repeat` | `d(Hel) d(Wor) d(lo) d(ld) u m(Hello) u m(World)`, completed | `HelWorlold` |
| `a_custom_agent_after_a_streaming_agent_is_not_lost` | `d(Hello) u m(Hello, a) AgentUpdated(b) m(World, b)`, completed | `HelloWorld` |
| `a_graph_answer_comes_once` | `d(Hello) u m(Hello, sink) m(Hello, graph)`, completed | `Hello` |
| `a_summary_stays_out_of_a_streamed_artifact` | `d(Hello) u m(Hello, a) m({"a":"Hello"}, par)`, completed | `Hello` |
| `a_summary_with_no_deltas_comes_out_as_before` | `m(Hello, a) m({"a":"Hello"}, par)`, completed | `Hello{"a":"Hello"}` |

- [ ] **Step 2: Run them.** `cargo test -p paigasus-helikon-runtime-agentcore --all-features --lib a2a`. Expected: tests 1, 2 and 4 fail. The other tests keep the behaviour of today.
- [ ] **Step 3: Implement.** `drive` makes `CutSignal::new(ctx.cancel().clone(), run_config.timeout)` before `run_streamed`. Replace `streamed_text` as the spec says in "A2A". Keep the check for provider data only. Call `note(&ev)` at the end of each loop step.
- [ ] **Step 4: Run the tests.** Expected: pass, and the full crate tests pass.
- [ ] **Step 5: Commit.** `fix(runtime-agentcore): SMA-1131 send the missing text of a finished message in a2a`

---

### Task 4: End of the live A2A stream

**Files:** Modify `$CR/src/a2a/cancel.rs`, `$CR/src/a2a/rpc.rs` (`sse_for_task`, tests).

**Interfaces — Produces:** `CancelRegistry::ended(&self, task_id: &str) -> Option<CancellationToken>`: a token that fires when the driver of the task ends.

- [ ] **Step 1: Write the failing tests.**

In `cancel.rs`: `ended_fires_on_remove`; `ended_is_there_after_a_cancel` (`cancel` returns true, `ended` is `Some` and not fired, `remove` fires it); `a_second_cancel_reports_false`; `a_new_register_for_one_id_fires_the_old_ended`.

In `rpc.rs`, with a `SlowStore` that wraps `InMemoryTaskStore` and sleeps 20 ms before each `append_event`:

- `a_cancelled_stream_ends_with_the_last_status_frame` (`multi_thread`, 2 workers): start `message/stream` on a seeded task with an agent that yields `d(Wor)`, waits for `ctx.cancel()`, then yields `u m(World)`. Read the body in a task. When the first artifact frame is in the store, send `tasks/cancel`. Assert: the frame texts join to `World`, and the last frame is a `status-update` with `canceled` and `final: true`.
- `a_resubscribe_during_the_cancel_gets_the_last_frame`: the same, with a `tasks/resubscribe` sent directly after the answer of `tasks/cancel`.
- `a_completed_stream_ends_with_the_last_status_frame`: `EchoAgent` with `SlowStore`.
- `a_hanging_driver_does_not_hold_the_stream` (`start_paused = true`): a runner whose event stream never ends after a cancel. The body ends, and the paused clock moved 10 seconds.
- `a_finished_task_with_no_driver_ends_at_once`: a seeded task in `Completed` with no final frame and no registry entry. The body ends with no wait.

- [ ] **Step 2: Run them.** Expected: the stream tests with `SlowStore` fail on the last frame.
- [ ] **Step 3: Implement.** Registry entry: `{ token, ended: CancellationToken, cancelled: bool }`. `cancel` fires the token, keeps the entry, and returns true only the first time. In `sse_for_task`: read `state.cancels.ended(task_id)` before `subscribe`. Then a stream that passes the events on, and remembers the next `seq` and if a payload had `final: true`. At its end, if no such payload came and `ended` is `Some`, wait `tokio::time::timeout(DRIVER_END_WAIT, ended.cancelled())` with `const DRIVER_END_WAIT: Duration = Duration::from_secs(10)`, subscribe again from the next `seq`, and pass the rest on. Do this one time. A failed second `subscribe` ends the stream with a debug log. The `TaskStore` trait and `InMemoryTaskStore` do not change.
- [ ] **Step 4: Run the tests** 5 times in a row. Expected: pass each time.
- [ ] **Step 5: Commit.** `fix(runtime-agentcore): SMA-1131 end a live a2a stream after its last frame`

---

### Task 5: AG-UI mapper

**Files:** Modify `$CR/src/agui/map.rs`, `$CR/src/agui/sse.rs`, `$CR/src/agui/ws.rs`, `$CR/src/lib.rs` (remove the `allow`).

**Interfaces — Consumes:** Task 1 and `json_tail` (Task 2). **Produces:** `EventMapper::with_cut_signal(self, cut: CutSignal) -> Self`. `EventMapper::new` uses `CutSignal::never()`.

- [ ] **Step 1: Write the failing tests** in `map.rs`. A helper `client_state(frames) -> (Vec<(String, String)>, Vec<(String, String, String)>)` does what `@ag-ui/client` 1.0.9 does: messages by id in the order of their first START with joined content, and calls by id with name and joined arguments. A second START for a known id appends. A START for an open id, and content for an id that is not open, panic. `cut_mapper()` has a fired token.

Text (cut, except where noted). Assert the messages:

| Test | Events | Messages |
| --- | --- | --- |
| `a_cut_message_continues_its_message` | `d(Wor) TurnStarted u m(World)` | one message `World`, two STARTs with one id |
| `an_open_message_continues_with_no_second_start` | `d(Wor) u m(World)` | one message `World`, one START |
| `a_mixed_message_gets_a_new_message_for_the_rest` | `d(Hel) d(Wor) u m(World)` | `HelWor`, `ld` |
| `a_message_with_no_deltas_after_sibling_deltas` | `d(Hel) u m(World)` | `Hel`, `World` |
| `interleaved_deltas_do_not_repeat` (never cut) | `d(Hel) d(Wor) d(lo) d(ld) u m(Hello) u m(World)` | `HelWorlold` |
| `a_graph_answer_comes_once` (never cut) | `d(hi) u m(hi, sink) m(hi, graph)` | `hi` |
| `a_summary_comes_out_as_before` (never cut) | `d(hi) u m(hi, a) m({"a":"hi"}, par)` | `hi`, `{"a":"hi"}` |
| `equal_texts_of_a_sequence_both_come_out` (never cut) | `m(hi, a) AgentUpdated(b) m(hi, b)` | `hi`, `hi` |

`a_continued_message_is_the_parent_of_the_next_call`: after `a_cut_message_continues_its_message`, a `ToolCallItem` with no deltas has the continued id as `parentMessageId`.

Tool calls (cut). Item `b_1`, name `lookup`, args `{"q":"abc"}`. Assert that the arguments parse to the args, and use `assert_tool_call_nesting`:

- `an_open_cut_call_is_completed`: delta `{"q": "ab`, item.
- `a_closed_cut_call_is_completed`: delta, `d(hi)`, item. Two STARTs with the same id, name and parent.
- `a_buffered_cut_call_uses_the_item`: another open call, delta of `b_1`, item. One span.
- `a_closed_call_with_a_buffered_part_is_completed`: `b_1` `{"q":`, `d(x)`, call `c` `{`, `b_1` ` "ab`, item `b_1`.
- `a_cut_call_with_an_alias_is_completed`: a second occurrence of the id; the alias gets the completion.
- `a_cut_escape_is_completed`: delta `{"q":"a\ud83d`, args `{"q":"a😀"}`.
- `one_id_in_two_branches_gets_no_completion`: `delta(call_0, search, {"q":"x"})`, `d(hi)`, `delta(call_0, pay, "")`, item `(call_0, search, {"q":"x"})`. The frames equal those of a mapper that is never cut.
- `a_different_name_gets_no_completion`.
- `no_cut_gives_no_completion`: the first case with a mapper that is never cut keeps the frames of today.

Transports: in `sse.rs`, `a_timeout_completes_the_message` (`start_paused = true`): a server with a run timeout, and an agent that yields `d(Wor)`, waits for its token, then yields `u m(World)`. The body gives `World`. In `ws.rs`, `an_interrupt_completes_the_message_of_the_old_run`: the same agent; a second client message starts a new run; the frames of the first run give `World`.

- [ ] **Step 2: Run them.** `cargo test -p paigasus-helikon-runtime-agentcore --all-features --lib agui`. Expected: the new tests fail, except those marked as the behaviour of today.
- [ ] **Step 3: Implement** the sections "AG-UI text" and "AG-UI tool calls" of the spec.
  - Rename the present `push` to a private `map_event`. The new `push` calls it, then `ledger.note(ev)`, so the early return for provider data only also counts.
  - Fields: remove `streamed_text`. Add `ledger: DeltaLedger`; `message_no: u32` for the tag, and `message_ids: HashMap<u32, String>`; `sent_args: HashMap<String, String>` by AG-UI id, filled where `TOOL_CALL_ARGS` goes out, removed at the item; `replaced_ids: HashSet<String>` with each provider id whose occurrence was replaced in `new_occurrence` before its item.
  - A continued message calls `ledger.appended`. A new message from an item gets its own number.
  - The completion reads the name from `call_names`. If no name is recorded, there is no completion.
  - `sse.rs` and `ws.rs`: make the `CutSignal` before the `tokio::spawn` of the run, from the run's token and `run_config.timeout`, and give it to the mapper.
  - Correct the module docs: "Ordering", "One active tool-call span" (one id can have a second span that appends), and a new section "# Partial deltas" with the limits of the spec.
- [ ] **Step 4: Run the full crate tests.** Expected: all pass, with no change to an existing assertion. Then `cargo clippy -p paigasus-helikon-runtime-agentcore --no-default-features --features a2a --all-targets -- -D warnings` and the same with `ag-ui`. Use `#[cfg_attr(not(feature = "..."), allow(dead_code))]` on a ledger method that only one feature uses.
- [ ] **Step 5: Commit.** `fix(runtime-agentcore): SMA-1131 complete partial messages and calls in ag-ui`

---

### Task 6: Runs with real workflow agents

**Files:** Create `$CR/tests/partial_deltas.rs`.

**Interfaces — Consumes:** only the public API: `AgentCoreServer::{a2a_router, agui_router}` and the builder with its run config (see `tests/agui.rs` and `src/server.rs`), `ParallelAgent::new(..).branch(..)`, `GraphAgent::builder().node(..).build()`, `LlmAgent`.

- [ ] **Step 1: Write the fixture.** Two `LlmAgent`s with a gated script model (steps `Emit(ModelEvent)`, `Notify(Arc<Notify>)`, `Wait(Arc<Notify>)`):
  - `b`, turn 1: `TokenDelta("The account")`, `ToolCallDelta(b_1, lookup, {"q": "ab)`, notify `g1`, wait `g2`, `TokenDelta(" has five entries.")`, `ToolCallDelta(b_1, c"})`, `Finish(ToolCalls)`. The tool `lookup` returns at once. Turn 2: `TokenDelta("The balance is 42.")`, `Finish(Stop)`.
  - `a`: wait `g1`, `TokenDelta("a-head")`, `ToolCallDelta(a_1, wait, {})`, `Finish(ToolCalls)`. The tool `wait` notifies `g2` and never returns.
  - A wrapper agent stores `ctx.cancel()` for the test. An `OnSubagentStop` or a model signal tells the test that `b` ended. The test asserts this signal before it checks the output.
- [ ] **Step 2: Write the tests**, one function for each combination of `ParallelAgent` / `GraphAgent`, A2A / AG-UI, cancel / timeout. The cancel fires the stored token after `b` ended. The timeout tests use `start_paused = true` and a 200 ms run timeout.
  - A2A, joined frames and stored artifact: `The accounta-head has five entries.The balance is 42.`
  - AG-UI, client state: messages `The account has five entries.`, `a-head`, `The balance is 42.`; the arguments of `b_1` parse to `{"q":"abc"}`; the call `b_1` has a result.
  - Normal ends: a one-node `GraphAgent` with a streaming agent gives its text once in A2A and AG-UI. A `ParallelAgent` with two streaming agents gives an A2A artifact with no JSON object, and an AG-UI message with the JSON object.
- [ ] **Step 3: Prove that the tests find the fault.** In a scratch copy (`git worktree add --detach` under the session scratchpad at `origin/main`), copy only this test file and run it. Expected: the cancel and timeout tests fail there. Remove the scratch worktree. Record the failures in the report.
- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-runtime-agentcore --all-features --test partial_deltas` 10 times. Expected: pass each time.
- [ ] **Step 5: Commit.** `test(runtime-agentcore): SMA-1131 cancel real workflow agents behind a2a and ag-ui`

---

### Task 7: Documents and gates

**Files:** `$CR/README.md`, `$CR/CHANGELOG.md`, `crates/paigasus-helikon-core/CHANGELOG.md`, `docs/book/src/concepts/runtimes.md`, `$CR/src/a2a/rpc.rs` (module docs), the spec.

- [ ] **Step 1: Write the text.** Use the list in the spec section "Behaviour changes to document", with the limits. The crate CHANGELOG gets "Fixed" and "Upgrade notes" under `[Unreleased]`. In the core CHANGELOG, if the SMA-1017 notes are still under `[Unreleased]`, change the two notes about `runtime-agentcore`: they apply when that crate does not have the correction of SMA-1131. Do not change a released section.
- [ ] **Step 2: Correct the spec** where the implementation differs, and state that the last-frame fault also occurred in normal runs.
- [ ] **Step 3: Run the gates.**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
bash scripts/check-book-sync.sh
npx markdownlint-cli2
mdbook build docs/book
```

Expected: each command ends with status 0. In this worktree, `markdownlint-cli2` can lint 0 files. If so, give it the changed paths and confirm that the count is not 0.

- [ ] **Step 4: Commit.** `docs(runtime-agentcore): SMA-1131 describe the completion of partial deltas`
