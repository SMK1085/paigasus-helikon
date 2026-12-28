# SMA-898 Cut After the Last Data Chunk Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A connection cut after a stop reason and usage ends a Gemini, OpenAI Chat or LiteLLM turn with `Finish`, not with `Err`.

**Architecture:** Each of the three provider crates gets a small private state machine, `CutState`. The translator feeds it one `ChunkFacts` for each data chunk. On a transport error, the driver asks the translator if the turn is complete. If it is, the driver runs its normal end-of-stream flush. The conformance suite gets one new scenario and new expected results for Gemini.

**Tech Stack:** Rust, `eventsource-stream` 0.2, `reqwest`, `async-openai` 0.43 types, `tracing`.

**Spec:** `docs/superpowers/specs/2026-12-28-sma-898-cut-after-last-data-chunk-design.md`. Read "The rule" before each task.

## Global Constraints

- Work only in `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-898`. `G`, `O`, `L` = `crates/paigasus-helikon-providers-gemini`, `-openai`, `-litellm`. `C` = `tests/provider-stream-conformance`.
- No change in `paigasus-helikon-core`, Anthropic, Bedrock, or the behavior, error values and log lines of the Responses backend. No public API change. No version bump.
- A clean end of the body, `[DONE]`, cancellation, and the buffered stop reason keep their behavior.
- The WARN message is exactly `response body cut after a complete turn`. It has one field, `kind`: `timeout`, `decode`, `body` or `other`. No URL, no error text, no response content. Targets: `paigasus::gemini::sse`, `paigasus::openai::chat`, `paigasus::litellm::sse`. Each `tracing` macro needs a `target:`.
- Comments and docs: short, active Simplified Technical English. Docs pass `RUSTDOCFLAGS="-D warnings"`. Mark each hand-written wire body `HAND-AUTHORED, not captured (SMA-898)`.
- Commits: scope `providers` or `providers-openai` only (`providers-gemini` and `providers-litellm` are not in the allowlist). End each message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`. Use explicit paths with `git add`.
- Do not move HEAD, switch branches, stash or push. If a commit fails on the 1Password signature, stop and report it.
- Run each command in the foreground until it ends.

## Review Focus

- A cut inside `data: [DONE]` must give `Finish` (Tasks 2 and 3).
- Gemini sends CRLF frames. A cut after a CRLF-framed last chunk must give `Finish` (Task 1).
- A Gemini safety stop has no content parts. With usage and then a cut, it gives `Finish(ContentFilter)` (Task 1).
- The server stalls after the last chunk and the client read timeout fires. The turn completes, and `kind` is `timeout` (Task 2).
- The Responses backend must still give `Err(Transport)` for a cut before `response.completed` (Task 2 runs its existing tests).

## Shared code: `CutState`

Tasks 1, 2 and 3 each create this file as a private module. The crates share no code, so each has a copy. Copy it exactly and adapt only the module doc.

```rust
//! Decides if a cut response body still holds a complete turn (SMA-898).

/// What one data chunk says about the end of the turn.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ChunkFacts {
    /// The chunk contradicts a complete turn, in every state.
    pub(crate) contradicts: bool,
    /// The chunk has content.
    pub(crate) content: bool,
    /// The chunk has a usable stop reason.
    pub(crate) stop: bool,
    /// The chunk has a token count that is not zero.
    pub(crate) usage: bool,
}

/// What a cut of the body means at this point of the stream.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CutState {
    /// No stop reason yet.
    #[default]
    Open,
    /// A stop reason came, but no usage with it or after it.
    StopSeen,
    /// The turn is complete if the body is cut now.
    Complete,
    /// Data came that contradicts a complete turn. This state is final.
    Spoiled,
}

impl CutState {
    /// The state after one parsed data chunk.
    pub(crate) fn after(self, f: ChunkFacts) -> Self {
        match self {
            Self::Spoiled => Self::Spoiled,
            _ if f.contradicts => Self::Spoiled,
            Self::StopSeen | Self::Complete if f.content => Self::Spoiled,
            _ if f.stop && f.usage => Self::Complete,
            Self::Open if f.stop => Self::StopSeen,
            Self::StopSeen if f.usage => Self::Complete,
            same => same,
        }
    }

    /// The state after a data chunk that the driver skipped.
    pub(crate) fn after_skipped(self) -> Self {
        match self {
            Self::Open => Self::Open,
            _ => Self::Spoiled,
        }
    }
}
```

Each copy has these unit tests (`f(..)` builds `ChunkFacts`):

- `stop_with_usage_completes`: `Open` + stop + usage + content → `Complete`.
- `usage_after_stop_completes`: stop → `StopSeen`; usage → `Complete`.
- `usage_before_stop_does_not_count`: usage → `Open`; stop → `StopSeen`.
- `content_after_stop_is_final`: from `StopSeen` and from `Complete`, content → `Spoiled`; then usage → `Spoiled`; then stop + usage → `Spoiled`.
- `repeated_stop_with_content_spoils`: `Complete` + stop + usage + content → `Spoiled`.
- `repeated_stop_with_usage_completes`: `StopSeen` + stop + usage → `Complete`.
- `contradiction_spoils_every_state`: from all four states → `Spoiled`.
- `skipped_chunk_spoils_after_a_stop`: `Open` → `Open`; `StopSeen`, `Complete`, `Spoiled` → `Spoiled`.
- `empty_chunk_changes_nothing`: the default facts keep all four states.

OpenAI Chat skips no chunk, so its copy omits `after_skipped` and its test.

## Shared test pattern: `cut_body_wire.rs`

Tasks 1, 2 and 3 each create `tests/cut_body_wire.rs` with `mod common;`. It has:

- `async fn serve(payload: Vec<u8>, end: End) -> String` with `enum End { Cut, Clean }`. Copy the server from `serve_cut_body` in `O/tests/responses_transport_error.rs`. `Clean` also writes `0\r\n\r\n` before the shutdown. The payload is bytes, because one test sends invalid UTF-8.
- `async fn collect(base_url: String) -> Vec<Result<ModelEvent, ModelError>>`, with a 10 s timeout, from the same file.
- The thread-local log capture from `O/tests/live.rs` (`LINES`, `LineCapture`, `FieldSink`, `capture_lines`). Record the event target and level too.
- `fn assert_finish(events, reason)`: no `Err`, exactly one `Finish`, it is the last item, and it has `reason`.
- `fn assert_cut_error(events)`: the last item is `Err(ModelError::Transport(_))`, and there is no `Finish`.

---

### Task 1: Gemini

**Files:**

- Create: `G/src/cut_guard.rs`, `G/tests/cut_body_wire.rs`
- Modify: `G/src/lib.rs` (`mod cut_guard;`), `G/src/stream.rs`, `G/src/model.rs`, `G/Cargo.toml` (dev-dependency `tracing-subscriber = { workspace = true }`), `Cargo.lock`
- Modify: `C/src/declines.rs`, `C/src/lib.rs` (docs only), `C/tests/conformance.rs` (module `gemini` and its doc)

**Interfaces:**

- Produces: `StreamTranslator::note_skipped_chunk(&mut self)`, `StreamTranslator::complete_if_cut(&self) -> bool`, `fn cut_kind(e: &reqwest::Error) -> &'static str` in `cut_guard.rs`. Tasks 2 and 3 use the same names in their own crates.

- [ ] **Step 1: Write `cut_guard.rs`** with the shared code, its unit tests, and `cut_kind`: `is_timeout()` → `timeout`, then `is_decode()` → `decode`, then `is_body()` → `body`, else `other`. Run `cargo test -p paigasus-helikon-providers-gemini cut_guard`. Expected: PASS.

- [ ] **Step 2: Write the failing translator tests** in `G/src/stream.rs`. Each feeds JSON chunks to `consume` and asserts `complete_if_cut()`. `U` = `"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":1}`.

| Test | Chunks | Expected |
| --- | --- | --- |
| `stop_with_usage_is_complete` | text + `STOP` + `U` | true |
| `stop_without_usage_is_not_complete` | text + `STOP` | false |
| `empty_text_part_after_stop_keeps_complete` | `STOP` + `U`; part `{"text":""}` | true |
| `function_call_after_stop_spoils` | `STOP` + `U`; `functionCall`; `U` only | false |
| `unknown_part_after_stop_spoils` | `STOP` + `U`; part `{"executableCode":{}}` | false |
| `continuation_never_completes` | `CONTINUATION` + `U`; `U` only | false |
| `continuation_after_stop_spoils` | `STOP` + `U`; `CONTINUATION` + `U` | false |
| `blank_or_unspecified_stop_does_not_count` | `""` + `U`; and `FINISH_REASON_UNSPECIFIED` + `U` | false for both |
| `zero_usage_does_not_count` | `STOP` + `"usageMetadata":{}` | false |
| `skipped_chunk_after_stop_spoils` | `STOP` + `U`; `note_skipped_chunk()` | false |

- [ ] **Step 3: Implement the translator part.** Compute the facts from `candidates[0]` and `usage_metadata` before the fields are moved. Content: a part with non-empty `text`, a part with `function_call`, or a part with neither. `contradicts`: `finishReason == "CONTINUATION"`. Usage: `prompt_token_count` or `candidates_token_count` is not zero. Run the Step 2 tests. Expected: PASS.

- [ ] **Step 4: Write the failing wire tests** in `G/tests/cut_body_wire.rs`. Model `gemini-3.8-flash`. All end with `End::Cut`, except where the table says "clean".

| Test | Body | Expected |
| --- | --- | --- |
| `content_then_cut_is_an_error` (control) | text | `assert_cut_error` |
| `complete_turn_then_cut_finishes` | text; text + `STOP` + `U` | `Usage` before `Finish(Stop)`; one WARN line with the exact message, the target and a `kind`; no captured line contains `127.0.0.1` or `error decoding` |
| `crlf_framed_turn_then_cut_finishes` | the bytes of `C/fixtures/gemini/zero_arg_tool_call.raw` (`include_bytes!`) | one `ToolCallDelta` named `get_current_time`; `Finish(ToolCalls)` |
| `safety_stop_then_cut_finishes` | `{"candidates":[{"finishReason":"SAFETY"}],U}` | `Finish(ContentFilter)` |
| `stop_without_usage_then_cut_is_an_error` | text + `STOP` | `assert_cut_error` |
| `continuation_then_cut_is_an_error` | text + `CONTINUATION` + `U` | `assert_cut_error` |
| `skipped_chunk_then_cut_is_an_error` | text + `STOP` + `U`; `data: {not json` | `assert_cut_error` |
| `error_object_after_a_complete_turn_is_an_error` | text + `STOP` + `U`; the 503 event from `gemini_streaming.rs` | last item `Err(Unavailable)`, no `Finish` |
| `part_of_an_event_then_cut_finishes` | text + `STOP` + `U`; `data: {"candidates":[{"con` with no newline | `Finish(Stop)` |
| `invalid_utf8_then_clean_end_is_an_error` | text + `STOP` + `U`; bytes `ff fe`; clean | last item `Err(Transport)`, no `Finish` |

Run: `cargo test -p paigasus-helikon-providers-gemini --test cut_body_wire`. Expected: the "finishes" tests FAIL, the others PASS.

- [ ] **Step 5: Implement the driver part** in `G/src/model.rs`. In the `Some(Err(e))` arm: if `e` is `EventStreamError::Transport(ref t)` and `complete_if_cut()` is true, log the WARN with `cut_kind(t)`, then flush `end_of_stream(&mut translator)` with the cancel check before each item, and return. Otherwise keep the current `Err`. Call `note_skipped_chunk()` before the `continue` for an unparseable payload. Correct the `end_of_stream` doc: a cut after a complete turn also reaches it. Run the Step 4 tests. Expected: PASS.

- [ ] **Step 6: Run the conformance suite and see it fail.** Run: `cargo test -p paigasus-helikon-provider-stream-conformance gemini`. Expected: FAIL on `ErrorAfterStopReason`.

- [ ] **Step 7: Update the Gemini conformance rows.**
  - `DECLINED`: add `("gemini", Scenario::ErrorAfterStopReason, "stop reason and usage are on the same chunk, which completes the turn")`. `script` returns `None` for it, and `stream` declines with the same reason. Follow the declines that `openai_responses` has.
  - `END_OF_BODY_TERMINATION` becomes `&[]`. Its doc says that no subject has this termination now, and that the table stays so that a new one needs a reviewed row.
  - `fixture_finish_reason(ErrorAfterTerminalEvent)` returns `Some(FinishReason::Stop)`. The script does not change.
  - `error_after_terminal_event_script_cuts_after_the_turn` compares with `script(Scenario::TruncatedAfterStopReason)`.
  - Rewrite the module doc section "`ErrorAfterTerminalEvent` is end-of-body termination", the comments at that arm, and the section on `usageMetadata` where it is now false. Cite the SMA-898 probe.
  - Run: `cargo test -p paigasus-helikon-provider-stream-conformance`. Expected: PASS.

- [ ] **Step 8: Mutation checks.** Make `complete_if_cut` return `false`: `ErrorAfterTerminalEvent` fails with `NoFinishAtTerminalEvent`. Then make it return true for `StopSeen` too: `stop_without_usage_then_cut_is_an_error` fails. Undo both. Put the output lines in the task report.

- [ ] **Step 9: Lint and commit.** `cargo fmt --all`, then `cargo clippy -p paigasus-helikon-providers-gemini -p paigasus-helikon-provider-stream-conformance --all-features --all-targets -- -D warnings`. Commit: `fix(providers): SMA-898 complete a gemini turn when the body is cut after the last chunk`.

---

### Task 2: OpenAI Chat

**Files:**

- Create: `O/src/backend/cut_guard.rs`, `O/tests/cut_body_wire.rs`
- Modify: `O/src/backend/mod.rs`, `O/src/backend/transport.rs`, `O/src/backend/chat.rs`, `O/src/backend/responses.rs` (one line)

**Interfaces:**

- Consumes: the shared code above.
- Produces, in `transport.rs`:

```rust
/// An error of the SSE stream.
pub(crate) struct SseError {
    /// The mapped error.
    pub(crate) error: ModelError,
    /// The kind of the cut, if the response body was cut. `None` for a
    /// decoding error of the SSE parser.
    pub(crate) cut: Option<&'static str>,
}
pub(crate) type SseStream = BoxStream<'static, Result<String, SseError>>;
```

- [ ] **Step 1: Write `cut_guard.rs`** with the shared code (without `after_skipped`), `cut_kind` as in Task 1 Step 1, and the unit tests. Run them. Expected: PASS.

- [ ] **Step 2: Change `SseStream`.** Set `cut` from `cut_kind` before `transport_error` consumes the `reqwest::Error`. The `responses.rs` arm passes `e.error` to `gate_stream_error(.., "transport")`. The Chat arm yields `e.error` for now. Run `cargo test -p paigasus-helikon-providers-openai`. Expected: PASS, with no change to an existing assertion.

- [ ] **Step 3: Write the failing translator tests** in the `chat.rs` test module, for a new `ChatTranslator::complete_if_cut(&self) -> bool`. `U` = `"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}`.

| Test | Chunks | Expected |
| --- | --- | --- |
| `usage_chunk_after_stop_is_complete` | `finish_reason:"stop"`; `choices:[]` + `U` | true |
| `stop_alone_is_not_complete` | `finish_reason:"stop"` | false |
| `usage_on_the_stop_chunk_is_complete` | `finish_reason:"stop"` + `U` | true |
| `repeated_stop_with_usage_is_complete` | `"stop"`; `"stop"` with an empty delta + `U` (the OpenRouter form) | true |
| `tool_call_after_stop_spoils` | `"stop"`; tool-call delta; `U` | false |
| `refusal_after_stop_spoils` | `"stop"`; `delta.refusal:"no"`; `U` | false |
| `zero_usage_does_not_count` | `"stop"`; `U` with zeros | false |
| `ignored_error_value_spoils` | `"stop"`; `U`; `note_ignored_error()` | false |

- [ ] **Step 4: Implement the translator part.** Content over all choices: non-empty `content`, non-empty `refusal`, or a non-empty `tool_calls` list. Usage: `prompt_tokens` or `completion_tokens` is not zero. Add `note_ignored_error(&mut self)`, which applies `ChunkFacts { contradicts: true, .. }`. Run the Step 3 tests. Expected: PASS.

- [ ] **Step 5: Write the failing wire tests** in `O/tests/cut_body_wire.rs` with `OpenAiModel::chat`.

| Test | Body, then `End::Cut` | Expected |
| --- | --- | --- |
| `content_then_cut_is_an_error` (control) | text | `assert_cut_error` |
| `complete_turn_then_cut_finishes` | text; `"stop"`; `U` | as in Task 1, with this target |
| `length_stop_then_cut_finishes` | text; `"length"`; `U` | `Finish(Length)` |
| `name_only_tool_call_then_cut_finishes` | the `name_only_chunks!` body of `O/tests/cancellation.rs`, or its LiteLLM form if there is none | the named `ToolCallDelta`, then `Finish(ToolCalls)` |
| `stop_without_usage_then_cut_is_an_error` | text; `"stop"` | `assert_cut_error` |
| `error_object_after_a_complete_turn_is_an_error` | text; `"stop"`; `U`; `{"error":{"message":"m","type":"server_error"}}` | last item `Err`, no `Finish` |
| `error_text_after_a_complete_turn_is_a_cut_error` | text; `"stop"`; `U`; a valid empty chunk with `"error":"overloaded"` | `assert_cut_error` |
| `part_of_the_done_line_then_cut_finishes` | text; `"stop"`; `U`; `data: [DO` with no newline | `Finish(Stop)` |
| `invalid_utf8_then_clean_end_is_an_error` | text; `"stop"`; `U`; bytes `ff fe`; `End::Clean` | last item `Err(Transport)`, no `Finish` |
| `read_timeout_after_a_complete_turn_finishes` | text; `"stop"`; `U`; then the server holds the socket. The client has `reqwest::Client::builder().read_timeout(300 ms)`. | `Finish(Stop)`; `kind` is `timeout` |
| `no_item_after_a_cancel_in_the_flush_of_a_cut_body` | the name-only tool-call body. Cancel when the `ToolCallDelta` arrives. | the next poll gives `None` |

If `kind` in the timeout test is not `timeout`, reqwest wraps the timeout. Then check the `source()` chain in `cut_kind` in this crate and in Gemini.

- [ ] **Step 6: Implement the driver part** in `chat.rs`. In the `Some(Err(e))` arm: if `e.cut` is `Some(kind)` and `complete_if_cut()` is true, log the WARN, flush `finish()` with the cancel check before each item, and return. Otherwise yield `e.error`. Call `note_ignored_error()` for a non-null `error` value that is not an object. Correct the "single end-of-stream site" comment and the `invoke` doc. Run Step 5. Expected: PASS.

- [ ] **Step 7: Run the crate and the conformance suite.** `cargo test -p paigasus-helikon-providers-openai --all-features` and `cargo test -p paigasus-helikon-provider-stream-conformance`. Expected: PASS. `ErrorAfterStopReason` still gives `Err` for `openai/chat`.

- [ ] **Step 8: Mutation check.** Remove the cancel check on the new arm: the cancel test fails. Undo it.

- [ ] **Step 9: Lint and commit** as in Task 1. Commit: `fix(providers-openai): SMA-898 complete a chat turn when the body is cut after the usage chunk`.

---

### Task 3: LiteLLM

**Files:**

- Create: `L/src/cut_guard.rs`, `L/tests/cut_body_wire.rs`
- Modify: `L/src/lib.rs`, `L/src/stream.rs`, `L/src/model.rs`

**Interfaces:** Consumes the shared code. Uses the names of Task 1: `note_skipped_chunk`, `complete_if_cut`, `cut_kind`.

- [ ] **Step 1: Write `cut_guard.rs`** as in Task 1 Step 1. If Task 2 changed `cut_kind`, use the changed form.

- [ ] **Step 2: Write the failing translator tests** in `L/src/stream.rs`: the first seven rows of the Task 2 Step 3 table, without `refusal_after_stop_spoils`, and:
  - `reasoning_after_stop_spoils`: `"stop"`; `delta.reasoning_content:"x"`; `U` → false. The same for `delta.reasoning`.
  - `blank_stop_does_not_count`: `finish_reason:""` + `U` → false.
  - `empty_usage_object_does_not_count`: `"stop"`; `"usage":{}` → false.
  - `skipped_chunk_after_stop_spoils`: `"stop"` + `U`; `note_skipped_chunk()` → false.

- [ ] **Step 3: Implement the translator part.** Read `choices[0]` only, as `consume` does. Content: non-empty `content`, `reasoning_content` or `reasoning`, or a non-empty `tool_calls` list. A stop reason that is blank after `trim()` does not count. Run Step 2. Expected: PASS.

- [ ] **Step 4: Write the failing wire tests** in `L/tests/cut_body_wire.rs`: all rows of the Task 2 Step 5 table, except `length_stop…`, `error_text…` and `read_timeout…`. Use the `name_only_chunks!` body of `L/tests/cancellation.rs`. Add:
  - `captured_turn_then_cut_finishes`: the bytes of `C/fixtures/litellm/zero_arg_tool_call.raw` without the `data: [DONE]` frame → one named call, `Finish(ToolCalls)`.
  - `skipped_chunk_then_cut_is_an_error`: text; `"stop"`; `U`; `data: {not json` → `assert_cut_error`.

- [ ] **Step 5: Implement the driver part** in `L/src/model.rs`, as in Task 1 Step 5, with `translator.finish()`. Correct the module doc and the `finish` doc in `stream.rs`. Run Step 4 and `cargo test -p paigasus-helikon-provider-stream-conformance`. Expected: PASS.

- [ ] **Step 6: Mutation check, lint and commit.** Remove the cancel check on the new arm: the cancel test fails. Undo it. Commit: `fix(providers): SMA-898 complete a litellm turn when the body is cut after the usage chunk`.

---

### Task 4: The `ErrorBeforeEndSentinel` scenario

**Files:**

- Modify: `C/src/lib.rs`, `C/src/declines.rs`, `C/src/fakes.rs`, `C/tests/conformance.rs`

**Interfaces:** Consumes the driver behavior of Tasks 2 and 3. Produces `Scenario::ErrorBeforeEndSentinel`.

- [ ] **Step 1: Add the variant** after `ErrorAfterTerminalEvent` in the enum and in `ALL`. Doc: "A complete turn through the last data chunk, then the body is aborted before the end sentinel (`[DONE]`)." Add it to `expects_stop_reason`, the token-delta floor group, the "no `Err`" exclusion, and each exhaustive match. Do not add a `_` arm. The conforming fakes give `[TokenDelta, Usage, Finish(Stop)]` and declare `Some(Stop)`.

- [ ] **Step 2: Write the failing floor tests** in `C/src/lib.rs`, next to the `ErrorAfterTerminalEvent` tests:
  - `[TokenDelta, Usage, Finish(Stop)]`, `Some(Stop)` → no floor result;
  - `[TokenDelta, Usage, Err]`, `Some(Stop)` → `NoFinishAtTerminalEvent`;
  - `[TokenDelta, Finish(Stop)]`, `Some(Stop)` → `InsufficientEvidence`;
  - `[TokenDelta, Usage, Finish(ToolCalls)]`, `Some(Stop)` → `FinishReasonMismatch`;
  - `[TokenDelta, Usage, Finish(Stop), Err]` → no floor result, and `classify` gives `EventAfterFinish`;
  - `[TokenDelta, Usage, Err]`, `None` → `InsufficientEvidence` with the text "ErrorBeforeEndSentinel needs a declared FinishReason".
  - In `fakes.rs`: `(Fake::ErrAfterFinish, Scenario::ErrorBeforeEndSentinel, Violation::EventAfterFinish)`.

- [ ] **Step 3: Implement the floor.** Share the in-band branch of `ErrorAfterTerminalEvent`. `None` always gives the `InsufficientEvidence` above and never reaches the end-of-body branch. Update the docs of `floor_violation`, `fixture_finish_reason` and `NoFinishAtTerminalEvent`. Run `cargo test -p paigasus-helikon-provider-stream-conformance --lib`. Expected: PASS.

- [ ] **Step 4: Serve or decline it for each subject.** `openai_chat` and `litellm`: split `clean_stop()` into `through_usage()` plus `done()`. The new arm is `(through_usage(), None, Ending::Abort)` with `Some(FinishReason::Stop)`. Add these `DECLINED` rows, and the same reasons in the subjects and in the fake subjects that use those names:

| Subject | Reason |
| --- | --- |
| `gemini` | `the wire has no end sentinel; the last data chunk is the terminal event` |
| `openai/responses` | `the terminal event is the last data event` |
| `anthropic` | ``a cut before `message_stop` is `ErrorAfterStopReason` `` (no space before the last quote) |
| `bedrock` | ``the wire has no end sentinel after `metadata` `` (no space before the last quote) |

- [ ] **Step 5: Add the guard tests** `error_before_end_sentinel_script_cuts_before_done` in `openai_chat` and `litellm`: `ending == Ending::Abort`, `gate_after == None`, and the chunks plus `done()` equal the `CleanStop` chunks. Add the rule to the "Adding a subject" doc at the top of `conformance.rs`. Update the crate doc of `lib.rs` with a pointer to this spec. Run the full suite. Expected: PASS.

- [ ] **Step 6: Mutation checks.** For Chat and for LiteLLM: make `complete_if_cut` return `false` → `ErrorBeforeEndSentinel` fails with `NoFinishAtTerminalEvent`. Make it return true for `StopSeen` → `ErrorAfterStopReason` fails. Change one script to `Ending::Clean` → its guard test fails. Undo all. Put the output lines in the task report.

- [ ] **Step 7: Lint and commit.** Commit: `test(providers): SMA-898 add a scenario for a cut before the end sentinel`.

---

### Task 5: mdBook sentence and full gates

**Files:** Modify `docs/book/src/concepts/model-providers.md`.

- [ ] **Step 1: Add the sentence** after "or after a mid-stream error.": "A provider can treat a transport error after a complete turn as the end of the stream. The stream then gives `Finish` and no `Err`. Gemini, OpenAI Chat and LiteLLM do this when a stop reason and usage arrived and no content followed."

- [ ] **Step 2: Run the full gates.**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
npx --no-install markdownlint-cli2 --no-globs docs/book/src/concepts/model-providers.md
```

Expected: all pass. The local stable `rustc` can be older than CI. If only `trybuild_ui` differs, report it and do not re-bless.

- [ ] **Step 3: Commit.** `docs(docs): SMA-898 describe a cut after a complete turn`.

## For the PR body

- The three mutation results of Tasks 1, 2, 3 and 4.
- Upgrade notes: a cut after a stop reason and usage now gives `Finish`, not `Err(Transport)`. An error object that the server sends after a `finishReason` still fails the run.
