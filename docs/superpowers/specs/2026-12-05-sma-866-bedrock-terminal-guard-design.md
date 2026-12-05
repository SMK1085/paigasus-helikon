# SMA-866: Bedrock stream: no event after the terminal event

## Intent

The Bedrock stream translator (`crates/paigasus-helikon-providers-bedrock/src/stream.rs`)
can give an item after its terminal event. This breaks the core event-ordering
contract (`crates/paigasus-helikon-core/src/model.rs`, `Model::invoke` docs).
The ticket names two paths:

- A second `MessageStop` after `Metadata` gives a second `Finish`.
- A second `Metadata` after `Finish` gives a `Usage` after `Finish`.

The spec challenge found two more paths with the same cause:

- `ContentBlockStart(ToolUse)` in forbid mode (`tool_choice` = `None`) after
  `Finish` gives an `Err` after `Finish`. The refused-tool branch checks only
  `refused_tool_call`, not `terminal_emitted`.
- `ContentBlockDelta` after a terminal event gives `TokenDelta`,
  `ToolCallDelta` or `ReasoningDelta`. After a refused tool call this can occur
  on a valid stream: a text block can follow the refused tool block, and its
  text deltas then go out after the `Err`.

Real Bedrock streams send `MessageStop` and `Metadata` once, so the first three
paths need a malformed stream. The fourth does not.

## The contract that applies

- `Finish` is the terminal event. Nothing follows it.
- An `Err` is terminal for every event except `Usage`. After an `Err`, only
  `Usage` snapshots for the same response may follow.

The conformance checker (`tests/provider-stream-conformance/src/check.rs`)
reports both violations (`EventAfterFinish`, `EventAfterError`).

## Approaches

- **A. Block `Usage` only after `Finish`. Keep `Usage` after an `Err`.**
  (Chosen by Sven.) This matches the core contract. It keeps the pinned test
  `a_refused_tool_call_yields_err_then_usage_and_nothing_else`. It keeps the
  token count of a refused tool call for a direct `Model::invoke` caller. (The
  core agent loop stops at the first `Err` and does not read that `Usage`.)
  It needs one more state bit, because `terminal_emitted` does not tell
  `Finish` from `Err`.
- **B. Block every event after any terminal event**, as the first ticket
  criterion says literally. The code is smaller, but it removes the `Usage`
  after an `Err`, changes a pinned test, and is stricter than the contract.
  Rejected.

The Anthropic translator has similar guards, with one deliberate difference:
it blocks `Usage` after any terminal event, including its `Err`, and it does
not guard content deltas. Do not "align" Bedrock with Anthropic later without a
new decision. The `StreamTranslator` doc comment must say this.

## Design (approach A)

1. **State.** Add `finish_emitted: bool` to `StreamTranslator`. One private
   helper sets the terminal state: for a `Finish` it sets both
   `terminal_emitted` and `finish_emitted`; for an `Err` it sets only
   `terminal_emitted`. Both terminal sites use the helper: the end of
   `finish_events` (whose last item is `Ok(Finish)` or the both-tools `Err`)
   and the refused-tool branch. Add
   `debug_assert!(!self.finish_emitted || self.terminal_emitted)` in the helper.
   Keep two booleans, not an enum: five existing tests read `t.terminal_emitted`.
2. **One gate at the top of `consume()`.** When `terminal_emitted` is `true`:
   - a `Metadata` event with `finish_emitted == false` (that is, after an `Err`)
     gives only its `Usage`. It does not touch `pending_stop_reason` and calls
     no `finish_events`;
   - every other event gives no item.

   The gate replaces the existing guard in the `ContentBlockStop` arm. It covers
   `MessageStop`, `Metadata` after `Finish`, `ContentBlockStart` (forbid mode
   included), `ContentBlockDelta` and `ContentBlockStop`. The `Usage`
   computation moves into a private helper, so that the gate and the `Metadata`
   arm use the same code.
3. **Logging.** The gate writes one `tracing::debug!` line on target
   `paigasus::bedrock::stream` for each dropped `MessageStop`, `Metadata` or
   `ContentBlockStart`. It does not log each dropped delta (that would give one
   line per token). Rules:
   - a `MessageStop` after a refused tool call is the normal wire order. Log it
     with its own message ("stop after a refused tool call") and the
     `stop_reason` field, not as a malformed stream;
   - a dropped `Usage` after `Finish` logs its token counts;
   - a dropped `MessageStop` logs its `stop_reason`.
4. **`finish()` (EOF flush).** Return an empty `Vec` when `terminal_emitted` is
   `true`, as the Anthropic translator does. A reason buffered before a refused
   `Err` can still be pending at EOF; today `finish_events` handles that case
   with its `refused_tool_call` early return. Keep that early return as defence
   in depth.
5. **Doc comments.** Update the module doc (the event-order section), the
   `StreamTranslator` doc (the difference from Anthropic), the `consume()` doc
   (the gate), the `finish()` doc and the `finish_events` doc ("It sets
   `terminal_emitted` when ...").

## Tests (unit tests in `stream.rs`)

Add a test helper `assert_contract(&[Result<ModelEvent, ModelError>])` that
checks: at most one `Finish`; no item after `Finish`; only `Usage` after the
first `Err`. Use it in every new test. Each new test must fail against the
unchanged code; the implementer runs each one once against `main` and records
the failure. Exception: the two `both_tools_err_keeps_usage_*` tests are
regression pins. They keep the `Usage` after an `Err` (approach A), so they
pass on both the unchanged and the changed code.

- `MessageStop`, `Metadata`, `MessageStop`: exactly `[Usage, Finish]`.
- `MessageStop`, `Metadata`, `Metadata`: exactly `[Usage, Finish]`.
- Metadata-first: `Metadata`, `MessageStop`, `Metadata` gives `[Usage, Finish]`;
  `Metadata`, `MessageStop`, `MessageStop` gives `[Usage, Finish]`.
- Forbid mode: `MessageStop`, `Metadata`, `ContentBlockStart(ToolUse)` gives
  `[Usage, Finish]`, with no `Err`.
- Text, tool and reasoning deltas after `Finish` give no item.
- Forbid mode, a valid order: refused tool block, then a text block with a
  delta, then `MessageStop`, `Metadata`: exactly `[Err, Usage]`.
- Both-tools `Err` in synthesis mode, `MessageStop` first: anchor start, real
  start, `MessageStop(ToolUse)`, `Metadata`, `Metadata` gives exactly
  `[Usage, Err, Usage]`. This test proves that `finish_emitted` stays `false`
  after the `Err`.
- The same, `Metadata` first: starts, `Metadata`, `MessageStop`, `Metadata`
  gives `[Usage, Err, Usage]`.
- Both-tools `Err`, then a second `MessageStop`: exactly one `Err`.
- White-box: set `pending_stop_reason = Some(EndTurn)`,
  `terminal_emitted = true`, `finish_emitted = true`; `finish()` is empty.
- Exhaustive: every sequence of length 1 to 4 over the events
  `message_stop(EndTurn)`, `message_stop(ToolUse)`, `metadata`,
  `tool_use_start(1, ..)`, `text_delta(0, ..)`, `tool_delta(1, ..)`,
  `content_block_stop(1)`, in three modes (plain, forbid, synthesizing), then
  `finish()`. Each result must pass `assert_contract`. (7^4 + ... = 2800
  sequences per mode, so the test is fast.)
- The existing pinned test `a_refused_tool_call_yields_err_then_usage_and_nothing_else`
  stays unchanged.

## Non-goals

- No change to the Anthropic translator or to other providers.
- No change to the core contract text.
- No change to the stream loop in `model.rs`.
- Two `MessageStop` events before any terminal event: the last reason wins, as
  today. Out of scope.

## Remaining risk (out of scope)

The stream loop in `model.rs` yields a transport `Err` with no terminal check.
A connection reset after `Metadata` gives `[.., Finish, Err]`. The Anthropic
`model.rs` has the same gap. Proposed follow-up: one Linear issue for both
providers.

## Other calls

- Linear: change the first acceptance criterion of SMA-866 to "After `Finish`,
  no later Bedrock event gives an item. After an `Err`, a later `Metadata`
  gives only its `Usage`, and every other later event gives no item."
- Docs: the mdBook and crate READMEs need no change. `mod stream` is private,
  and the change adds no public API.
- Release: commit type `fix(providers)`. No hand-bumped version; release-plz
  bumps the crate.
