# SMA-564: one rule for the stream translator `finish()` return shape

Linear: [SMA-564](https://linear.app/smaschek/issue/SMA-564). Related: SMA-533
(the cross-provider stream conformance suite) and SMA-863 (which changed the
Anthropic and Bedrock shapes).

## Intent

Each provider crate has a stream translator. At a clean end of stream, the
driver loop calls `finish()` on the translator to flush buffered state and the
terminal `Finish`. The six translators do not agree on the return type of
`finish()`, and no comment tells a reader why. The ticket's acceptance
criterion permits two results: one shape across all six, or a documented
reason at each site that keeps a different shape.

## Current state (2026-12-05)

The table in the ticket is out of date. SMA-863 (PR #402) changed the
Anthropic and Bedrock `finish()` from `Option<…>` to `Vec<Result<…>>`. SMA-866
and SMA-891 then added the terminal-event guards. Today:

| Translator | `finish()` returns | Can `finish()` give an error? |
|---|---|---|
| `providers-anthropic/src/stream.rs` | `Vec<Result<ModelEvent, ModelError>>` | Yes: `Refused` on `refusal`, `Other` when a synthesized-output turn also calls a real tool |
| `providers-bedrock/src/stream.rs` | `Vec<Result<ModelEvent, ModelError>>` | Yes: `Other` on a both-tools or wrong-tool violation in synthesized-output mode |
| `providers-gemini/src/stream.rs` | `Vec<Result<ModelEvent, ModelError>>` | No. It returns `Vec::new()` or `vec![Ok(Finish)]`. The fallback arm gives `FinishReason::Other`, not an `Err` |
| `providers-openai/src/backend/chat.rs` | `Vec<ModelEvent>` | No |
| `providers-litellm/src/stream.rs` | `Vec<ModelEvent>` | No |
| `providers-openai/src/backend/responses.rs` | (no `finish()`) | n/a |

All six translators are in private modules with no re-export. Bedrock's
`StreamTranslator` is `pub`, but inside the private `mod stream;`. No trait in
`paigasus-helikon-core` covers them. So no published API changes.

## Goals

- One rule for the shape, applied at all six sites:
  - A translator whose flush cannot fail returns `Vec<ModelEvent>`.
  - A translator whose flush can fail returns
    `Vec<Result<ModelEvent, ModelError>>`.
- Gemini `finish()` changes to `Vec<ModelEvent>`, because it cannot fail.
  After the change, the compiler enforces this.
- The two Gemini driver call sites (`providers-gemini/src/model.rs`, the EOF
  arm and the `[DONE]` arm) change from `yield ev` to `yield Ok(ev)` **on the
  same line**. No line is added or removed in `model.rs`, because the
  conformance suite cites line numbers in that file (`conformance.rs`
  near lines 4097, 4421, 4510 and 4520).
- Each `finish()` doc comment states which shape it uses and why.
- The two fallible `finish()` doc comments (Anthropic, Bedrock) also state
  the invariant that the drivers depend on: **when an item is `Err`, it is
  the only item.** The drivers yield every item with no early return, so
  this invariant keeps the core rule "only `Usage` after an `Err`"
  (`paigasus-helikon-core/src/model.rs`) true.
- `ResponsesTranslator` gets a doc comment on the type that says why it has
  no `finish()`. It gives two reasons:
  1. The stop reason and the optional `Usage` arrive in one event
     (`response.completed` or `response.incomplete`). One `consume` call
     emits "`Usage` when present, then `Finish`". So a stop reason is never
     buffered.
  2. The only buffer, `pending_args`, holds argument deltas that have no
     `call_id` and no name yet. No end of stream can emit them, because a
     synthetic `ToolCallDelta` is forbidden (see the comment in the
     `function_call_arguments.delta` arm). They are logged and dropped (see
     the next goal).
  A stream that ends without a terminal event is a truncation, and the
  driver emits no `Finish` for it. The comment must agree with the existing
  rationale in `tests/provider-stream-conformance/tests/conformance.rs`
  (the "Why this subject declines four scenarios" block).
- **Every drop of orphan `pending_args` in `responses` gives one `warn!`
  line (added at Sven's request at Gate 1).** Today only `response.completed`
  logs the drop. `response.incomplete` and a truncated stream drop the
  orphans with no log. The design:
  - A new method `ResponsesTranslator::warn_unresolved_pending(&mut self)`,
    named as the LiteLLM method that does the same job. It returns `()`. It
    emits no event, so it is not a flush and not a `finish()`. If
    `pending_args` is not empty, it logs one `warn!` with the number of
    orphans (target `paigasus::openai::responses`), and then clears the map.
    The log records only the count, never the argument text.
  - The `response.completed` arm calls this method in place of its own
    `warn!` block. Because the method clears the map, a later call logs
    nothing. So the orphans are logged once, not twice.
  - The `response.incomplete` arm calls the method too, before it builds the
    terminal events.
  - The driver's `None =>` arm calls the method before `return`. This covers
    a truncated stream. After `response.completed` or `response.incomplete`
    the map is empty, so this call logs nothing.
  - The cancellation arm and the error arms do not call it. They do not
    change.
  - The log message must not claim a cause. A good form: "argument deltas
    for item_ids that never resolved were dropped; they are not emitted".
  - Tests use the crate's capture helper (`src/test_tracing.rs`): one
    `warn!` on `response.completed` with orphans, one on
    `response.incomplete` with orphans, one on EOF with orphans and no
    terminal event, none on EOF after `response.completed` with orphans
    (no double log), and none when there are no orphans.
  - This adds a log line, not a `ModelEvent`. The event sequence does not
    change, so the conformance anti-goal stays true.

## Non-goals

- The `consume()` return shapes. They also differ, but the ticket covers only
  `finish()`.
- A shared trait in core. The translators have different inputs and
  different state, and the trait would add public API for no caller.
- Any change to `gate_stream_error` or to the terminal-event flags.
- The cancel check inside the `finish()` yield loops. Anthropic and Bedrock
  check `cancel.is_cancelled()` before each item. Gemini, LiteLLM and OpenAI
  Chat do not. Making them match changes behaviour in a race window. That is
  a different issue.

## Anti-goals

- No provider's observable event sequence changes. The SMA-533 conformance
  suite (`tests/provider-stream-conformance`) must stay green, with no change
  to its scripts, assertions or line citations.
- No empty `finish()` on `responses` only for symmetry.
- A type must not claim "can fail" for a flush that cannot fail.

## Approaches

- **A. One shape everywhere.** All five `finish()` return
  `Vec<Result<ModelEvent, ModelError>>`. The driver code is the same at each
  site. The cost: the type of Chat, LiteLLM and Gemini says "can fail", and
  these translators never fail.
- **B. Two shapes, one rule (picked by Sven).** The type tells the reader if
  the flush can fail. Only Gemini changes its signature. The other sites get
  a doc comment.

The SMA-863 design (`2026-11-25-sma-863-zero-delta-tool-call-design.md`)
assumed approach A: it moved Anthropic and Bedrock "to gemini's shape" and
left SMA-564 open for the rest. Approach B replaces that direction. Anthropic
and Bedrock keep the fallible shape because their flush can fail. Gemini
moves to the infallible shape because its flush cannot.

## Constraints

- PR #436 (open) changes `providers-litellm/src/stream.rs` and
  `providers-openai/src/backend/chat.rs`. Its diff adds no error path to
  either `finish()` (checked 2026-12-05). Rebase on `main` after #436 merges.
  After the rebase, check again that neither `finish()` can fail.
- SMA-892 (another session) adds a terminal flag and a `gate_stream_error` to
  the `responses` translator. It changes the `Some(Err(e))` arm of the loop,
  not the `None => return` arm. The new comment goes on the type only, not on
  the driver arm. The `None =>` arm gets one method call (see Goals). That
  line is next to the lines SMA-892 changes, so whichever PR merges second
  may need a small manual rebase. The comment describes why there is no
  flush, not how the terminal guard works, so it stays true after SMA-892.
- The Gemini callers of `finish()` that change with the type:
  `providers-gemini/src/translate/mod.rs` (`fixture_events`, which maps
  `Result::unwrap` over the output) and five unit tests in `stream.rs`. The
  test that calls `is_empty()` needs no edit.

## Release

The diff touches source files in five published crates: anthropic, bedrock,
gemini, openai and litellm. release-plz assigns bumps by file path, so each
gets a patch bump, and the facade gets a cascade bump. No hand bump. Three of
these releases (anthropic, bedrock, litellm) contain only doc comments. The
openai release contains the new log line. No mdBook page or crate `README.md`
describes the translators, so no book or README edit is necessary.

## Left to the builder

- The exact words of each doc comment.
- The commit type. My call: two commits. `refactor(providers)` for the
  shape change and the doc comments. `fix(providers-openai)` for the log
  line, because it fills a gap in the diagnostics.
