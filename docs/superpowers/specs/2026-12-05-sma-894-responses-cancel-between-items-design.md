# SMA-894: no stream item after a cancel, also inside one event (OpenAI)

Linear: [SMA-894](https://linear.app/smaschek/issue/SMA-894). Found in the
SMA-892 spec challenge (PR #438). Related: SMA-891 (PR #435).

Parts marked "decided by Sven at Gate 1 (2026-12-06)" are decisions that Sven made at Gate 1. He
accepted every recommended answer. The PR text says that the Chat `Finish`
fix matters only for OpenAI-compatible servers that send a tool call with no
`arguments` fragment (decided by Sven at Gate 1 (2026-12-06)).

## Intent

The core contract (`Model::invoke` docs, `crates/paigasus-helikon-core/src/model.rs`)
says that an implementation MUST NOT emit `Finish` on cancellation. It also
says that the stream must end when the `CancellationToken` fires.

The OpenAI Responses loop (`invoke` in
`crates/paigasus-helikon-providers-openai/src/backend/responses.rs`) checks the
token only in the `tokio::select!` before it reads the next SSE event. One SSE
event can give more than one item. `response.completed` gives `Usage` and then
`Finish` (`terminal_events`). The loop yields the items of one event with no
check between them:

```rust
Ok(events) => {
    for ev in events {
        yield Ok(ev);
    }
}
```

A `stream!` generator stops at each `yield`. The consumer gets `Usage` and can
cancel before it polls again. On the next poll the generator continues the
`for` loop and yields `Finish`. So the consumer sees `Finish` after its cancel.
This is deterministic. It does not depend on a race.

The Anthropic loop (`crates/paigasus-helikon-providers-anthropic/src/model.rs`)
and the Bedrock loop (`crates/paigasus-helikon-providers-bedrock/src/model.rs`)
check `cancel.is_cancelled()` before each yield inside their batch loops. They
do not have this gap.

Who sees the bug: a user that calls the model stream without a wrapper. The
core agent loop reads the stream with no cancel check of its own
(`crates/paigasus-helikon-core/src/agent.rs`, around line 1552).
`RetryingModel` (`crates/paigasus-helikon-runtime-tokio/src/retry.rs`, around
lines 211-232) runs a `biased` `select!` before each `next()`, so it hides the
bug for a model that it wraps.

## What the code shows (survey of every provider loop)

| Loop | Multi-item batch | `Finish` after cancel reachable? | Other item after cancel reachable? |
|---|---|---|---|
| openai Responses, `invoke` | `consume` gives `[.., Usage, Finish]` | **Yes**: cancel on `Usage` | Yes |
| openai Chat, `invoke` (`backend/chat.rs`) | `finish()` gives `[flushed ToolCallDelta.., Finish]`; `consume` gives several items | **Yes, but only on a server that sends a tool call with no `arguments` fragment.** api.openai.com does not send this shape (see below) | Yes |
| litellm (`providers-litellm/src/model.rs`) | Same shape as openai Chat | Yes, with the same qualifier as openai Chat | Yes |
| gemini (`providers-gemini/src/model.rs`) | `consume` gives several items; `finish()` gives only `Finish` | No | Yes (for example `ToolCallDelta`, `ProviderData`, `Usage` of one chunk) |
| anthropic | Checks before each yield in its batch loops | No | No |
| bedrock | Checks before each yield in its batch loops | No | No |

Notes on the table:

- In openai Chat, `Usage` comes from `consume` and `Finish` comes from
  `finish()` at end of stream. A `select!` with the cancel arm runs between
  them. So the `Usage`-then-`Finish` window of the ticket does not exist in
  Chat. The gap in Chat is inside `finish()`: a zero-argument tool call keeps
  its name in a buffer, and `finish()` gives the name and then `Finish`
  (`zero_argument_call_flushes_name_before_finish`, a unit test in `chat.rs`).
- The name stays in the buffer only when no non-empty `arguments` fragment
  arrives (`chat.rs`, the `!args_frag.is_empty()` condition). The
  api.openai.com zero-argument capture
  (`tests/provider-stream-conformance/fixtures/openai_chat/zero_arg_tool_call.raw`)
  sends `"arguments":""` and then `"arguments":"{}"`. The LiteLLM capture
  (`fixtures/litellm/zero_arg_tool_call.raw`) also sends `"{}"`. On those
  wires the name goes out from `consume`, and `finish()` gives only `Finish`.
  So the Chat `Finish` gap needs an OpenAI-compatible server that sends no
  `arguments` fragment at all (the "sole-delta zero-argument shape" of
  SMA-547). No capture of that shape is on record.
- In openai Chat, one chunk can give several items from `consume`: a
  `TokenDelta` and a `Usage` together, or two `ToolCallDelta`s from one
  `tool_calls` array. The vendored type `CreateChatCompletionStreamResponse`
  permits `choices` and `usage` in one chunk. So a non-`Finish` item after a
  cancel is reachable in Chat on any server that sends such a chunk.
- In Gemini, `finish()` gives one item. So `Finish` cannot follow a cancel.
  Non-`Finish` items of one chunk can follow a cancel.

## Goals

- After the consumer cancels, the OpenAI Responses stream gives no more items.
  This includes the items of one SSE event.
- The same for the OpenAI Chat loop, in the same crate. (decided by Sven at Gate 1 (2026-12-06).
  The ticket asks to check Chat. The gap there is real and the fix is
  the same two lines.)
- A test for each loop shows the fix. Each test fails on `main`.

## Non-goals

- No change to the translators (`ResponsesTranslator`, `ChatTranslator`).
- No change to the SMA-892 terminal guard.
- No change to how the loop reads the upstream stream. SMA-893 and SMA-896 own
  that (see "Merge with the sibling tickets").
- No fix in `providers-litellm` or `providers-gemini` in this change. They are
  outside the ticket scope. See "Follow-ups".
- No change to the stream conformance suite. See "Conformance suite".

## Anti-goals

- Do not add a check before the `yield Err(..)` sites that follow the
  `select!` directly. No `await` and no `yield` is between the `select!` and
  these yields, so the consumer cannot cancel between them. (A cancel from
  another thread can occur there, but a check only narrows that window; it
  cannot close it.) Anthropic and Bedrock also do not check there.
- Do not emit anything on cancel (no `Err(Cancelled)`, no `Usage`). The
  contract says the stream ends.

## Approaches

**A. Check before each yield in the batch loops (decided by Sven at Gate 1 (2026-12-06)).**
Add `if cancel.is_cancelled() { return; }` before each `yield Ok(ev)` inside a
`for` loop over a batch. This is the Anthropic and Bedrock pattern, and the
pattern the ticket names. The change is local to the yield path: one line per
site, three sites in total.

**B. Wrap the whole generated stream in a cancel guard.** A private helper in
the crate wraps the `stream!` output. On each poll it checks the token first
(a `biased` `select!` before each `next()`, as the production
`RetryingModel` in `runtime-tokio/src/retry.rs` does) and ends the stream when
it fired. This
covers every yield site now and in the future, and it does not touch the loop
body. So it does not conflict with SMA-893 and SMA-896 at all. Against it: a
second layer of cancel logic, a new helper, and a different pattern from the
Anthropic and Bedrock loops. A reader of the loop does not see the guard.

**C. Change the translators to return one item per call.** Rejected. It changes
two translators and their unit tests for a loop problem.

Recommendation: A. It is the smallest change, it matches the two other loops
that are already correct, and the ticket asks for it. The merge conflict with
SMA-893 and SMA-896 is one line and easy to resolve (see below). If Sven wants
the guard to hold for future yield sites by construction, B is the choice.

## Design (approach A)

### Responses loop (`backend/responses.rs`, `invoke`)

```rust
Ok(events) => {
    for ev in events {
        // No item after cancellation, so no Finish after cancel (SMA-894).
        if cancel.is_cancelled() { return; }
        yield Ok(ev);
    }
}
```

The check runs before the first item of a batch too. This narrows (it does
not close) the window where the token fires on another thread after the
`select!` but before the first yield.

### Chat loop (`backend/chat.rs`, `invoke`)

The same check before `yield Ok(ev)` in both batch loops:

- `for ev in translator.finish()` on the `None` arm (the reachable `Finish`
  gap).
- `for ev in translator.consume(chunk)` on the `Some(Ok(chunk))` arm (other
  items after cancel).

### Docs

- Update the `invoke` doc comment in both files. Today the Responses comment
  says the token is honoured "at both the initial request future and each poll
  of the upstream SSE stream". Add: "and before each item the loop yields, so
  no item follows a cancel, also inside one event (SMA-894)".
- No mdBook and no README change. The public API and the documented behaviour
  do not change; the crate now meets the contract that the docs already state.
  This is a conscious call, per CLAUDE.md.
- The PR text says that the Chat `Finish` fix is for OpenAI-compatible
  servers. api.openai.com does not send the shape that reaches it.
- No manual version bump and no CHANGELOG edit. The commit type is
  `fix(providers-openai)`. release-plz gives the patch bump and the facade
  cascade.

### Tests

All tests live in `crates/paigasus-helikon-providers-openai/tests/cancellation.rs`.
They use wiremock, as the other tests in that file do. Each test cancels from
the consumer side when it receives a given item. So the result does not depend
on timing. The precedent is `cancel_between_buffered_events_yields_no_finish`
in `crates/paigasus-helikon-providers-anthropic/tests/cancellation.rs`
(SMA-863), which also asserts a control.

1. **`responses_cancel_on_usage_yields_no_finish`.** Serve the captured fixture
   `tests/fixtures/responses_tool_call.txt`. Its `response.completed` carries
   `usage` (a fixture without `usage` would not work). Read the stream. When
   the consumer receives `Usage`, it calls `cancel.cancel()`. Assert as a
   control that `Usage` was received. Then assert that the stream ends
   (`next()` gives `None`) and that no `Finish` was received. Before the fix
   the next item is `Finish`.
2. **`chat_cancel_on_flushed_tool_name_yields_no_finish`.** Serve a
   hand-authored Chat body with one tool call that has no `arguments`
   fragment: a delta with `id`, `name` and no `arguments` key, then a
   `finish_reason: "tool_calls"` chunk, then a usage chunk, then
   `data: [DONE]`. When the consumer receives the `ToolCallDelta` that carries
   the name, it cancels. Assert that the stream ends and gives no `Finish`.
   Before the fix the next item is `Finish`.
   - Provenance (CONTRIBUTING.md, "Wire-format fixtures", rule 3):
     HAND-AUTHORED. The delta with no `arguments` key comes from the vendored
     type `FunctionCallStream`, whose `arguments` is `Option<String>`
     (async-openai 0.43, `src/types/chat/chat_.rs`, around line 1287). The
     order of the finish chunk, the usage chunk and `[DONE]` comes from the
     capture `tests/provider-stream-conformance/fixtures/openai_chat/zero_arg_tool_call.raw`.
     The header states that api.openai.com does not send this tool-call
     shape: its capture sends `"arguments":"{}"`.
   - Assert first that the name arrives only after `Usage` (that is, from
     `finish()`). If a future translator change emits the name earlier, the
     test must fail loudly, not pass for the wrong reason.
3. **`chat_cancel_inside_one_chunk_yields_nothing_more`.** Serve one
   hand-authored chunk that carries `"content":"hi"` and `usage` together,
   then `data: [DONE]`. Provenance: HAND-AUTHORED; the shape (`choices` and
   `usage` in one chunk) comes from the vendored type
   `CreateChatCompletionStreamResponse`. Cancel when the `TokenDelta`
   arrives. Assert that `next()` gives `None` and that no `Usage` was
   received. Before the fix the next item is `Usage`. This test covers the
   Chat `consume`-loop check.
4. **Mutation check (in the plan, not committed).** Remove each of the three
   new `is_cancelled` lines and confirm that its matching test fails.

Also update the doc comment of `uncancelled_stream_emits_exactly_one_finish`
in `tests/cancellation.rs` (around lines 90-95). It says that a cancel "after
the finish chunk but before EOF" is unreachable with wiremock. A cancel from
the consumer side on `Usage` reaches that interleaving deterministically. The
comment must say so, and name the `select!` arm as what keeps `Finish` out in
that case.

The existing tests `cancellation_before_first_chunk_yields_no_events` and
`uncancelled_stream_emits_exactly_one_finish`, and the Responses streaming
tests, must stay green. They show that an uncancelled stream still ends with
`Finish`.

## Merge with the sibling tickets

- **SMA-893 and SMA-896** will probably change how `invoke` in
  `backend/responses.rs` reads the stream (a `serde_json::Value` / byot
  stream). They change the `Some(Err(e))` and `Some(Ok(event))` arms. This
  change adds one line inside the `for ev in events` loop of the
  `Some(Ok(event))` arm, and edits the `invoke` doc comment. A textual
  conflict is likely. To resolve it: keep the new arm of the sibling, and put
  the `is_cancelled` check before each `yield Ok(..)` that is inside a loop
  over a batch. SMA-893 also touches the Chat backend; the same rule applies
  there.
- **Build order (decided by Sven at Gate 1 (2026-12-06)):** SMA-894 builds in parallel with SMA-895 (no
  shared files). SMA-893 builds after SMA-894 and rebases on its branch.
  The original recommendation was: merge SMA-894 first. It is three lines and a
  test file, so it is the fastest to review. SMA-893 and SMA-896 then rebase
  onto it and keep the check. If they merge first, SMA-894 rebases and puts the
  check into their new loop. The test in `tests/cancellation.rs` goes through
  the public `invoke`, so it stays valid for either order.

## Conformance suite (SMA-895)

The suite declines `CancelAfterStopReason` for openai/responses with the reason
"stop reason and Finish are the same event". The suite cancels when the paced
server holds back the next wire chunk (a wire gate). On this wire `Usage` and
`Finish` come from one event, so no wire gate can fall between them. That
reason stays true after this fix. So this fix does not change the decline
(decided by Sven at Gate 1 (2026-12-06)).

To test the in-batch window for every subject, the suite needs a different
mode: cancel when the consumer receives a given item. That is new harness work,
not part of SMA-895 or SMA-894. The suite already rejected a cancel on a named
event (its design, section 6.1), because Anthropic emits `Usage` from
`message_start` (`tests/provider-stream-conformance/src/lib.rs`, around lines
336-344). So such a mode must choose the item per subject. See "Follow-ups".

## Follow-ups (not in this change)

1. `providers-litellm`: the same gaps as openai Chat. `finish()` flushes
   buffered tool names before `Finish`, and `consume` gives several items.
   Fix: the same check in its three batch loops in `src/model.rs` (finish on
   `None`, finish on `[DONE]`, and consume; around lines 155, 164 and 194).
   The `Finish` gap needs a server that sends no `arguments` fragment; the
   LiteLLM zero-argument capture sends `"{}"`.
2. `providers-gemini`: non-`Finish` items of one chunk can follow a cancel.
   Fix: the same check in its three batch loops in `src/model.rs` (around
   lines 150, 156 and 170).
3. Conformance suite: a consumer-side cancel mode ("cancel on receipt of item
   X", with X chosen per subject), so that every subject is tested for the
   in-batch window.

One Linear issue for 1 and 2 together, and one for 3 (decided by Sven at Gate 1 (2026-12-06)).

## Left to the builder

- The exact name of the tests and of the hand-authored body constant.
- Whether the Chat test body lives inline in the test (as
  `uncancelled_stream_emits_exactly_one_finish` does) or in `tests/fixtures/`.
  Inline is recommended: it is a hand-authored body that one test uses.

## Spec challenge (Stage 2)

Verdict: APPROVE WITH CHANGES. No blocker. All findings are folded in:

- MAJOR: the Chat test body named a unit test as its shape source. It now
  names the vendored type and a capture, and the Chat row says that
  api.openai.com does not send the shape that reaches the `Finish` gap.
- MAJOR: the Chat `consume`-loop check had no test. Test 3 now covers it.
- MINOR: "closes the race" is now "narrows"; the anti-goal is scoped to a
  cancel from the consumer; the table says "in its batch loops".
- MINOR: approach B cites the production `RetryingModel`, not a test helper.
  The intent says who sees the bug.
- MINOR: the follow-up loop counts are corrected (three loops each).
- MINOR: the stale doc comment in `tests/cancellation.rs` is in scope.
- MINOR: test 1 asserts `Usage` as a control; the Anthropic precedent is cited.
- MINOR: follow-up 3 records the per-subject choice of the cancel item.
