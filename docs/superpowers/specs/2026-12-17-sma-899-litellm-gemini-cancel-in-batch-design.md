# SMA-899: LiteLLM and Gemini stream loops stop inside a batch on cancel

Status: approved at Gate 1 (2026-12-17)
Linear: [SMA-899](https://linear.app/smaschek/issue/SMA-899)
Related: SMA-894 (the same fix in the OpenAI loops), SMA-900 (the
`CancelOnItem` conformance mode and the `KNOWN_GAPS` table), SMA-958 (the
captures that the litellm conformance subject still needs).

## Intent

The core `Model` contract says that a stream ends when the cancellation token
fires, and that no `Finish` comes after a cancel. The LiteLLM and Gemini stream
loops check the token only in the `tokio::select!` before they read the next
SSE event. One translator call can give more than one item, and the loops yield
those items with no check between them. So a consumer that cancels after one
item can still get the next items of the same batch. For LiteLLM, one of these
items can be `Finish`.

The LiteLLM `Finish` case needs an upstream that sends a tool call with a name
and then no later delta for that call. The translator then keeps the name in a
buffer until `finish()`. The LiteLLM zero-argument capture
(`tests/provider-stream-conformance/fixtures/litellm/zero_arg_tool_call.raw`)
sends `"arguments":""` and then `"{}"`, so its name is released in `consume`
and does not reach this case. The SMA-547 captures show that LiteLLM passes
upstream tool-call fragments through without change, so an OpenAI-compatible
upstream that sends no later delta reaches it.

SMA-894 fixed the same gap in the OpenAI Responses and Chat loops. The
Anthropic and Bedrock loops already check the token before each batched yield.
This change brings the last two providers into line.

## Goals

- After a cancel, the LiteLLM and Gemini streams give no more items. This is
  also true inside one batch.
- A deterministic test shows this for each reachable batch path. The consumer
  cancels when it receives a given item, so no test depends on timing.
- The gemini `CancelOnItem` row leaves `KNOWN_GAPS`. The conformance suite then
  requires gemini to pass that scenario.

## Non-goals

- No change to the translators (`ChatTranslator`, `StreamTranslator`). They
  stay pure and know nothing about cancellation.
- No new litellm conformance capture. No LiteLLM capture gives a multi-item
  batch; SMA-958 tracks that. The litellm proof is crate-level tests.
- No change to the other providers. The core contract text is an open
  question, decided at Gate 1 (see "Core contract text").
- No public API change, so no mdBook or README edit. This is a conscious call:
  the fix changes behaviour only after a cancel, which the contract already
  describes.

## Approaches

1. **A cancel check before each `yield` in each batch loop (chosen).** Add
   `if cancel.is_cancelled() { return; }` as the first statement inside each
   `for` loop that yields translator output. This is the SMA-894 pattern and
   the pattern of the Anthropic and Bedrock loops. It is three lines per crate
   and keeps all providers the same.
2. **A private wrapper in each crate** that ends the stream when the token is
   cancelled (SMA-894 alternative B). This puts the check in one place per
   crate, but no other provider uses it, so the six providers would no longer
   share one pattern.
3. **Make the translators take the token and stop early.** This mixes
   transport concerns into pure translation code and makes the translator
   unit tests need a token. Rejected.

## Design

### LiteLLM (`crates/paigasus-helikon-providers-litellm/src/model.rs`)

Three batch loops get the check before the `yield`:

- `None` (end of body): `for ev in translator.finish() { … }`
- `[DONE]`: `for ev in translator.finish() { … }`
- each chunk: `for ev in translator.consume(chunk) { … }`

`finish()` gives the buffered tool names and then `Finish`. A cancel on a
flushed name must not give `Finish`. `consume` can give several items from one
chunk, for example `TokenDelta` and `Usage`.

### Gemini (`crates/paigasus-helikon-providers-gemini/src/model.rs`)

The same three loops get the check:

- `None`: `for ev in end_of_stream(&mut translator) { … }`
- `[DONE]`: `for ev in end_of_stream(&mut translator) { … }`
- each chunk: `for ev in translator.consume(chunk) { … }`. The check goes
  before `let is_err = ev.is_err();`. `consume` gives an `Err` only as the sole
  item of its batch (`src/stream.rs`, the in-stream error and blocked-prompt
  arms), so the check never drops an `Err` that follows an `Ok` in one batch.

`end_of_stream` gives at most one item (`Finish`), and the `select!` checks the
token just before it. For a consumer that cancels between two polls, the check
in the two `end_of_stream` loops changes nothing. For a cancel from another
task, it narrows the window between the `select!` and the `yield`; it does not
close it. It goes in for uniformity, so that a later change that makes
`finish()` give more items is safe. No deterministic test can reach it, and the
plan does not claim one.

A Gemini chunk carries `usageMetadata`, so a cancel inside a chunk drops the
`Usage` of that chunk. The consumer keeps the previous snapshot. This agrees
with SMA-894 (no item after a cancel, `Usage` included). The PR text says it.

### Placement

The check is the first statement in the loop body, before the `yield`. Above
each check goes the comment that the other providers use, with this ticket:
`// No item after cancellation, also inside one batch (SMA-899).` A search for
the comment then finds all sites.

When the consumer cancels between two polls, the generator resumes on the next
poll after the last `yield`, goes to the next loop iteration, sees the
cancelled token and returns. The check also runs before the first item of a
batch. For a consumer-side cancel this changes nothing, because the `select!`
caught it. For a cancel from another task it narrows the window between the
`select!` and the first `yield`; it does not close it.

### Tests

**LiteLLM** — new tests in
`crates/paigasus-helikon-providers-litellm/tests/cancellation.rs`, in the
style of the SMA-894 tests in
`crates/paigasus-helikon-providers-openai/tests/cancellation.rs`:

1. `consume` batch: one chunk with `content` and `usage` gives
   `[TokenDelta, Usage]`. The consumer cancels on `TokenDelta`. No item
   follows.
2. `finish()` at `[DONE]`: the name-only body. The chunk order is: one tool
   call delta with `id`, `name` and no `arguments` key; a finish chunk with
   `"delta":{}` and `"finish_reason":"tool_calls"`; a usage chunk; `[DONE]`.
   The name stays in the buffer only when all of these are true: the delta
   carries an `id`, no later delta for that call arrives (also not
   `"arguments":""` with no name), and the finish chunk has no `tool_calls`
   entry. Then `finish()` gives `[ToolCallDelta(name), Finish]`. The consumer
   cancels on the flushed name and asserts that `Usage` came before it, so the
   name came from `finish()` and not from `consume`. No item follows.
3. `finish()` at the end of the body: the same body without the `[DONE]` line.
   The same assertions.
4. A control test: with no cancel, test 1's body gives exactly
   `[TokenDelta, Usage]`, and the bodies of tests 2 and 3 give exactly
   `[Usage, ToolCallDelta(name), Finish]`. Without it, a body that stops
   giving the cut item, or a translator that releases the name from `consume`,
   lets a cancel test pass with no fix in place.

The module doc of `tests/cancellation.rs` says that a true mid-stream cancel is
not tested. The new tests make that false, so the doc changes in this PR.

**Provenance of the LiteLLM bodies.** Each hand-made body gets a header
(CONTRIBUTING.md, "Wire-format fixtures"). It says HAND-AUTHORED, not captured.
The `data:` framing, the envelope and the chunk order follow the capture
`tests/provider-stream-conformance/fixtures/litellm/zero_arg_tool_call.raw`
(tool chunk, finish chunk, usage chunk, `[DONE]`) and the fixture
`tests/fixtures/text_then_trailing_usage.txt`. The header says plainly that no
LiteLLM capture sends either shape (a name-only tool call with no later delta,
or `content` and `usage` in one chunk). It names the upstream that can send
them: an OpenAI-compatible server, whose fragments LiteLLM passes through
without change (SMA-547). The schema that permits both shapes is the OpenAI
Chat stream type that LiteLLM proxies (async-openai 0.43,
`FunctionCallStream.arguments: Option<String>` and
`CreateChatCompletionStreamResponse.usage`), the same source that the SMA-894
bodies cite. The crate's own `StreamChunk` is not a source, because that would
be circular. The header lists the envelope values that are not from a capture.

**Proof per line.** The implementation runs a mutation check, as SMA-894 did.
It removes one new check at a time and confirms that only its test fails:

- LiteLLM `consume` check → test 1 fails, tests 2 and 3 pass;
- LiteLLM `[DONE]` check → test 2 fails only;
- LiteLLM `None` check → test 3 fails only;
- Gemini `consume` check → the Gemini crate test fails, and the conformance
  suite reports `EventAfterCancel` for gemini `CancelOnItem`.

The PR body records this output and the gemini conformance result before and
after the fix. The removed row was the committed proof that the suite finds an
in-batch leak over real HTTP, so the PR record keeps that proof.

**Gemini** — the conformance suite is the main proof. Its `CancelOnItem`
scenario serves the captured zero-argument stream: chunk 0 gives
`[ToolCallDelta, ProviderData, Usage]`, and the consumer cancels on
`ToolCallDelta`. Today `KNOWN_GAPS` pins `EventAfterCancel` for gemini. After
the fix the pair passes, and the suite fails while the row stays ("passes …,
but KNOWN_GAPS has a row for it"). So the PR removes the row, and the suite then
requires the pass.

A crate-level test in
`crates/paigasus-helikon-providers-gemini/tests/cancellation.rs` (new file)
also covers the `consume` loop directly. It serves the CAPTURED fixture
`tests/fixtures/parallel_signed.sse` (SMA-827), so it needs no hand-made body.
Chunk 0 of that capture gives `[ToolCallDelta, ProviderData, Usage]`. The
consumer cancels on the first `ToolCallDelta`; no item follows. A control test
asserts that, with no cancel, the first three items are exactly
`[ToolCallDelta, ProviderData, Usage]`. This keeps a fast, crate-local signal
next to the code.

**Stop condition.** If gemini `CancelOnItem` fails after the fix with any
violation, the builder stops and reports. The builder does not add a new
`KNOWN_GAPS` row or change the scenario.

### Table and comment edits

- `tests/provider-stream-conformance/src/declines.rs`: remove the gemini row
  from `KNOWN_GAPS`. The table stays, empty (`&[]`), as the mechanism for a
  later gap. The doc comment on the table stays true.
- `tests/provider-stream-conformance/tests/conformance.rs`: the comment on the
  gemini `CancelOnItem` arm says the loop has no cancel check and that a known
  gap pins the result. Change it to say that the loop checks the token before
  each batched yield (SMA-899), so the scenario must pass.

## Constraints

- Every `tracing` macro needs a `target:`. This change adds none.
- Run the full gates before push: `cargo fmt`, the `--all-features` clippy,
  and the tests of the two provider crates and of
  `tests/provider-stream-conformance`.
- Commit and PR title `fix(providers): SMA-899 …`. The scopes
  `providers-litellm` and `providers-gemini` are not on the `.versionrc` and
  `pr-title.yml` allowlist. release-plz bumps each crate by file path, so both
  crates still get a patch bump. No hand bump.

## Left to the builder

- The exact test names and the envelope values in the hand-made bodies.
- Whether the LiteLLM tests share a `serve` helper with the existing test in
  `cancellation.rs`.

## Core contract text (decided at Gate 1)

SMA-900 left this question to SMA-899. The `Model::invoke` doc in
`crates/paigasus-helikon-core/src/model.rs` forbids `Finish` on a cancel and
says that the stream ends when the token fires. It does not say "no item at all
after a cancel". After this change, all six provider loops and the conformance
rule `EventAfterCancel` enforce the stricter rule.

- **A. Keep the core text in this PR as it is; file a follow-up in Linear
  (chosen by Sven at Gate 1, 2026-12-17; follow-up SMA-959).** A doc edit in `core/src` makes release-plz re-release core
  and cascade a patch bump to every dependent crate. A separate small docs PR
  makes that cost visible and keeps this PR to the two provider crates.
- **B. Change the core doc in this PR.** One PR closes the question, but this
  bug fix then triggers a workspace-wide release.
- **C. Leave the text as it is, with no follow-up.** The suite rule and the
  SMA-894 decision record the stricter rule, but the public contract does not.

## Challenge log (Stage 2, 2026-12-17)

Verdict: APPROVE WITH CHANGES. No BLOCKER.

Folded in:

- MAJOR: the name-only bodies get a usage chunk before the end, the cancel test
  asserts that `Usage` came before the name, and the control asserts the exact
  sequences.
- MAJOR: the LiteLLM provenance names its sources and says that no LiteLLM
  capture sends either shape.
- MAJOR: a per-line mutation check replaces the single "run before the fix".
- MAJOR: the scope is `providers`, because `providers-litellm` and
  `providers-gemini` are not on the allowlist.
- MINOR: the module doc of the LiteLLM `cancellation.rs` changes; the race
  wording says "narrows, does not close"; the Gemini `Err` statement is
  correct now; the Intent says when the LiteLLM `Finish` case can occur; the
  `Usage` drop is stated; the Gemini test uses the captured fixture; each check
  gets an `SMA-899` comment; approach 2 describes the per-crate wrapper; a stop
  condition is added.
- QUESTION: the PR body records the gemini conformance result before and after
  the fix.

Decided at Gate 1: option A. Sven chose to keep the core text in this PR
as it is. The follow-up is SMA-959.
