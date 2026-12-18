# SMA-961: a LiteLLM capture with a multi-item batch

Linear: SMA-961. This work also removes the `litellm` rows of SMA-858 and
SMA-859. Parent designs:
`docs/superpowers/specs/2026-12-17-sma-958-cancel-on-item-captures-design.md` and
`docs/superpowers/specs/2026-12-17-sma-900-cancel-on-item-design.md`.

## Intent

The conformance scenario `CancelOnItem` cancels when the consumer receives a
trigger item. It has test value only when one upstream chunk gives the trigger
and one or more items after it (a "batch"). SMA-958 found no LiteLLM stream with
a batch. SMA-899 then fixed the litellm loop, but the suite has no litellm test
of that fix on captured bytes. This work gets the capture and serves it.

## Goals

- The `litellm` subject serves `CancelOnItem` from a real capture and passes.
- The same capture serves `ReasoningCleanStop` and `ParallelToolCallCleanStop`.
- The three `litellm` rows leave `UNCAPTURED`.

## Non-goals

- No change to a production crate.
- No capture for another subject. SMA-858 and SMA-859 stay open for their other
  subjects.
- No capture with interleaved arguments. SMA-859 calls that shape the most
  valuable one. Here each call comes whole.
- No reasoning-to-text transition for `litellm`. The capture has no text. A
  comment on SMA-858 records that this shape still has no litellm capture.

## Anti-goals

- A fake upstream or hand-authored bytes.
- A trigger or a gate that lets the scenario pass with no test value.

## Approaches

Sven chose the capture from Ollama, and scope A.

- **Ollama backend (chosen).** A real model stream, no API key, and each version
  has a digest. For this subject the vendor is the proxy, so any backend is
  acceptable (SMA-958 design, "Approaches").
- **LiteLLM `mock_response` or a fake upstream.** Rejected: not a real model
  stream.
- **Claude with adaptive thinking.** Not run. It needs an API key, and it is not
  known if it gives a batch.

Scope A serves all three scenarios. Scope B was to serve `CancelOnItem` only and
change the text of the other two rows. The capture makes the text of those rows
false, so one of the two was necessary.

## The capture

`lfm2.5-thinking:1.2b` writes its calls as one list. The Ollama parser gives all
calls of the list in one chunk, and LiteLLM passes the chunk on. The probe record
is `docs/superpowers/probes/2026-12-18-sma-961-litellm-batch-probes/`.

| Field | Value |
|---|---|
| File | `tests/provider-stream-conformance/fixtures/litellm/reasoning_parallel_tools.raw` |
| Endpoint | `/v1/chat/completions` of the LiteLLM 1.98.0 proxy, image digest `sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305` |
| Wire model | the proxy alias `batch-ollama` |
| Upstream | `ollama_chat/lfm2.5-thinking:1.2b` (model id `95bd9d45385f`) on Ollama 0.40.24, image digest `sha256:f9a92abdf334d4b28a0f4549ba42b155382ed8cfb154e9a88411daa61fad8c60` |
| Time | 2026-12-18 21:34:32 UTC |
| Size | 26452 bytes, 137 frames |
| SHA-256 | `55472fb3e3d211069bde327b3975bae58bb82f006879616731c3c17a27bcf6a0` |

The request and the proxy config are next to it
(`reasoning_parallel_tools.request.json`,
`reasoning_parallel_tools.litellm_config.yaml`). Removed: nothing. Added:
nothing. Changed: nothing.

The frames, in order:

1. 133 chunks, each with `reasoning_content` only.
2. One chunk with two `tool_calls`: `get_weather` `{"city": "Berlin"}` at index 0
   and `get_weather` `{"city": "Paris"}` at index 1. Each has its own id.
3. One chunk with `finish_reason: "stop"`. LiteLLM does not send `tool_calls`
   here.
4. One usage chunk.
5. `[DONE]`.

No chunk carries text content.

## Design

### The script

The module gets the raw file with `include_bytes!`. A helper splits it after each
blank line (`\n\n`), so that each frame is one script chunk with its original
bytes. The module does not copy 137 literals into the source. The three arms use
the same chunks:

| Scenario | `gate_after` | Ending | Declared finish | Calls |
|---|---|---|---|---|
| `CancelOnItem` | the index of the two-call chunk, plus 1 (134) | `Clean` | `None` | none |
| `ReasoningCleanStop` | `None` | `Clean` | `Stop` | Berlin, Paris |
| `ParallelToolCallCleanStop` | `None` | `Clean` | `Stop` | Berlin, Paris |

`gate_after` is the literal 134. The guard test finds the chunk by its bytes and
compares.

### The subject

- `cancel_trigger()` returns `Some(CancelTrigger::FirstNamedToolCall)`. The
  trigger is the Berlin call and the follower is the Paris call. The translator
  gives one item per call, because each call has its id, name and arguments
  together.
- `fixture_channel_order(ReasoningCleanStop)` returns
  `Some(&[Channel::Reasoning, Channel::Tool])`. Other scenarios return `None`.
- `fixture_calls` returns the two calls for the two clean-stop scenarios.
- `request()` sends the tool and the user message of the capture for the three
  scenarios.
- `stream()` no longer returns `Uncaptured` for this subject.
- `encodes_stop_reason` stays measured from the bytes.
- `fixture_finish_reason` returns `Stop` for the two clean-stop scenarios,
  because the wire says `stop`. Core permits tool calls with `Stop`
  (`FinishReason` in `crates/paigasus-helikon-core/src/model.rs`). The comment
  cites that.

### Guard tests

1. The script of each of the three scenarios is the capture. The script comes
   from the file, so a comparison with the file alone cannot fail. The test also
   asserts: the file has 26452 bytes; there are 137 chunks; each chunk starts
   with `data: ` and has `\n\n` only at its end; the first 133 chunks carry
   `reasoning_content`; the last chunk is `data: [DONE]\n\n`. The doc comment
   carries the provenance, the model id, and these differences: the subject
   requests the model `prod-fast` and sends no `seed`, and the suite does not
   read the request body. It says that the SHA-256 is a record that no test
   checks.
2. `CancelOnItem` gates directly after the two-call chunk. That chunk has both
   city names. No chunk before it contains `"tool_calls"`. So the first named
   call is in the batch, and the follower comes from the same chunk.
3. Exactly one captured chunk has `FINISH_REASON_MARKER`, and its index is 134.
   `encodes_stop_reason` depends on that marker. This also proves that the stop
   reason is behind the gate.

### The tables

- Remove the three `litellm` rows from `UNCAPTURED`, and the comment above the
  `CancelOnItem` row.
- Remove `CancelOnItem` from `UNCAPTURED_SCENARIOS`. No row names it now, and a
  new row must then have a reviewed edit.
- Add no `KNOWN_GAPS` row. SMA-899 is on `main` (#495).

### Mutation check

One time, recorded in the PR. Remove the `cancel.is_cancelled()` check in the
loop over `translator.consume(chunk)`
(`crates/paigasus-helikon-providers-litellm/src/model.rs:222`). Expect
`EventAfterCancel` for `litellm` from
`cargo test -p paigasus-helikon-provider-stream-conformance`. Restore the check.
This scenario does not reach the two checks in the loops over
`translator.finish()` (lines 166 and 181). `tests/cancellation.rs` of the litellm
crate tests those.

### Docs

- The module doc of `litellm` in `tests/conformance.rs`: add the capture to the
  provenance list, and correct each statement that the capture makes false (for
  example "The one exception is the last bullet"). Say that no text run is
  covered for reasoning.
- The item comments of the `litellm` module that say "not served", "no capture"
  or "no claim": the docs and arms of `script`, `request`,
  `fixture_finish_reason`, `fixture_channel_order`, `cancel_trigger` and
  `stream`.
- `src/lib.rs`, the docs of `Scenario::ReasoningCleanStop` and
  `Scenario::ParallelToolCallCleanStop`. They promise text, one call and a
  tool-use stop reason. The new text: the text run is optional, there can be more
  than one call, and the wire can give a natural stop. `fixture_channel_order`
  declares the runs.
- `src/server.rs`: the comment that each fixture is "orders of magnitude smaller"
  than about 64 KB. This one is 26 KB. No `Ending::Abort` script uses it, so
  there is no change in behaviour.
- `src/lib.rs`: cite this design in the crate doc, and correct the comment on
  `PARALLEL_UNCAPTURED` ("every subject but `gemini`").
- `src/declines.rs`: correct the comments above the changed rows.
- The mdBook, the READMEs and the changelogs need no edit. The change is
  test-only.

### Commit type

`test(providers): SMA-961 ...`. The test crate does not publish, so release-plz
bumps nothing.

### Linear

SMA-858 and SMA-859 must stay open. Linear closes a linked issue on merge, so the
PR title, the PR body and the commit messages do not name them. A comment on each
issue records that its `litellm` row is done, and what is not covered.

**If a result differs from this document, the builder stops and reports.**

## Spec challenge (Stage 2)

The Opus challenger's verdict: approve with changes, no blockers. It traced the
code and found that all three scenarios pass, and that the mutation gives
`EventAfterCancel`. It ran no tests.

Folded in:

- MAJOR: two `Scenario` docs do not agree with the capture (no text, two calls,
  `stop`). Added to "Docs" and "Non-goals".
- MAJOR: guard test 1 could not fail. Added checks that can fail.
- MINOR: the marker check, the stale comments, the model and image ids, the
  request differences, how to run the probes, the mutation command, and the
  Linear rule.

Rejected: nothing. Its question about the missing `out/` file: the agent deleted
it on purpose, and `.gitignore` now covers it.

## Left to the builder

- The names of the constants and of the split helper.
- The exact wording of the comments.
