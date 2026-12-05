# SMA-881: map Nova 1 argument names back to their declared names

## Intent

Bedrock Nova Pro, Nova Lite and Nova Micro (Nova 1) remove the leading underscores from the top-level argument names of a tool call. A tool with the argument `_id` gets `{"id": "abc-1"}`. No error occurs, so the tool runs with arguments that do not match its schema. The same change occurs in structured output, because on Nova the provider synthesizes structured output as a forced tool (`translate/response_format.rs`).

SMA-877 maps the tool name back (`translate/tool_names.rs`, `ToolNameRestore`). It does not map the argument names back. This change does that.

## Evidence

### SMA-877 live test (2026-11-29, Converse stream)

`nova_1_underscore_tool_round_trip` (`crates/paigasus-helikon-providers-bedrock/tests/live.rs`) sent the tool `_x_tool` with the schema `{"properties":{"_id":{"type":"string"}},"required":["_id"]}`. Nova Pro, Lite and Micro called it with `{"id":"abc-1"}` (1 call each, `ToolChoice::Auto`). Nova 2 Lite called it with `{"_id":"abc-1"}`.

### SMA-881 probe (2026-12-05, `eu-central-1`)

The probe sent one tool with this schema:

```json
{"type":"object",
 "properties":{
   "_id":{"type":"string"},
   "_meta":{"type":"object","properties":{"_k":{"type":"string"},"plain":{"type":"string"}},"required":["_k","plain"]},
   "_tags":{"type":"array","items":{"type":"object","properties":{"_v":{"type":"string"}},"required":["_v"]}},
   "name__":{"type":"string"}},
 "required":["_id","_meta","_tags","name__"]}
```

It used two modes: a user tool `lookup_record` with `toolChoice: auto`, and the structured-output tool `paigasus_structured_output` with a forced `toolChoice`.

**Converse (not stream), 3 calls per model and mode, 24 calls.** All returned `stopReason: tool_use` and the same arguments in each group of 3.

| Model | Mode | Returned input |
|---|---|---|
| `eu.amazon.nova-pro-v1:0`, `eu.amazon.nova-lite-v1:0`, `eu.amazon.nova-micro-v1:0` | user tool and forced tool | `{"name__":"Bob","meta":{"_k":"k1","plain":"p1"},"id":"abc-1","tags":[{"_v":"t1"},{"_v":"t2"}]}` |
| `eu.amazon.nova-2-lite-v1:0` | user tool and forced tool | `{"_id":"abc-1","_meta":{"_k":"k1","plain":"p1"},"_tags":[{"_v":"t1"},{"_v":"t2"}],"name__":"Bob"}` |

**ConverseStream, 1 call per model and mode, 4 calls.** Raw event-stream bytes were captured for `eu.amazon.nova-pro-v1:0` and `eu.amazon.nova-2-lite-v1:0`, user tool and forced tool. All returned HTTP 200 and `stopReason: tool_use`. The Nova Pro captures start their input with `{"name__":"Bob","meta":{"_k":"k1","plain":"p1"},…`. The Nova 2 Lite captures start with `{"_id":"abc-1","_meta":{"_k":"k1","plain":"p1"},…`. Thus the stream path behaves as the non-stream path.

Findings:

- Nova 1 removes the leading underscore from top-level argument names only. It keeps `_k` and `_v`, which are nested in an object and in an array item.
- Nova 1 keeps trailing underscores (`name__`).
- The forced structured-output tool loses the underscores in the same way. Thus `ResponseFormat::JsonSchema` with a top-level `_id` property gives wrong JSON text on Nova 1.
- Nova Premier is not available in the account and is not tested. `strips_leading_underscores` includes it, as in SMA-877.
- Not tested: a top-level name with two or more leading underscores, `ToolChoice::Required` (`any`), and underscores in string values (`enum`, `const`). SMA-877 showed that Nova 1 removes all leading underscores from a tool name. The matching rule does not depend on the count.

Probe files: `/private/tmp/claude-501/-Users-smaschek-dev-paigasus-paigasus-helikon/e02e22f5-64a1-451f-936c-959d4c505e3f/scratchpad/probe/` (`run.sh`, `results.txt`, `req_user.json`, `req_forced.json`, and the four `stream_*.raw` captures). The capture script is `…/scratchpad/scripts/capture.py` (botocore SigV4, run with `uv run --no-project --with botocore python -I`). A reboot can delete these files, so the first implementation step copies the captures into the repo.

## Goals

- On a Nova 1 model, a user tool call that names a top-level argument without its leading underscores comes out of the stream with the declared argument name.
- On a Nova 1 model, `ResponseFormat::JsonSchema` output has the declared top-level property names.
- On a Nova 1 model, a schema where two top-level property names are equal after the leading underscores are removed fails at request build. The error names the tool (or the structured-output format name), both property names and the cause.
- Calls to tools that have no top-level property starting with `_` keep their incremental argument deltas.
- A held call never disappears from the stream. On every path where the core sees a call today, it still sees it.

## Non-goals

- No change to the wire request. The provider sends the declared schema unchanged.
- No rename of nested keys. The probe shows that Nova 1 keeps them.
- No restore of keys that are not declared in the top-level `properties` (`additionalProperties`, `patternProperties`, `ResponseFormat::JsonObject`).
- No change to other families, to Nova 2, or to opaque ARNs (`strips_leading_underscores` gives `false` for them, as in SMA-877).
- No change to the native structured-output path. On Bedrock it runs only for the Anthropic family: `builder.rs` rejects thinking on other families (`BuildError::NotAnthropicFamily`), and `fallback.rs` switches to native only for Anthropic.
- No change to the core crate.
- No new CI job.

## Anti-goals

- A rename that changes a key the model sent correctly. A returned key that is a declared top-level property is never renamed.
- A rename that overwrites a key. A key is not renamed when the declared name is already in the object.
- Changed text when no key is renamed. The original input goes out byte for byte.

## Approaches

- **A. Restore the keys by schema (chosen by Sven).** At request build, collect the top-level property names that start with `_` from each schema that the model sees. In the stream, hold the input of a call to an affected tool until its block stops. Then rename the keys and send the input once. It matches what SMA-877 did for tool names, and tools with `_id` work on Nova 1.
- B. Reject at request build. On Nova 1, a top-level property name that starts with `_` gives an error. It is small, but such tools cannot run on Nova 1.

Within A, the depth is my call: **top level only**. The probe shows that Nova 1 keeps nested keys. A walk of nested schemas adds code for a case that no probe showed. If a later probe shows a nested change, the map can grow without a change to the stream side.

## Design

### Types

Add `ArgNameRestore` in `translate/tool_names.rs`. It is the map for one schema:

- the set of declared top-level property names, and
- a map from the stripped form (all leading `_` removed) to the declared name, for declared names that start with `_`.

It has one method, `restore(&self, input: &str) -> Option<String>`. It returns `None` when nothing changed (see "Matching rule").

Add a wrapper type (name left to the builder, for example `NameRestore`) that holds the existing `ToolNameRestore` and a map from the **spec name** to `ArgNameRestore`. The wrapper replaces `ToolNameRestore` in the single `tool_names` field of `PreparedConverse`, `fallback::Sent` (both branches, which use `std::mem::take`) and the `StreamTranslator::tool_names` setter. Do not add the argument maps to `ToolNameRestore` itself: its name and its tests assume tool names only.

### Map build (request build)

Build the argument maps only in `build_prepared` (`translate/mod.rs`), and only when `strips_leading_underscores(model_id)` is `true`. Otherwise the maps are empty.

Build them from the **final `ToolSpecification`s**, just before `assemble_tool_config`: read each spec's `input_schema` with `document::document_to_value`, and key the map by the spec name. This uses the exact schema that goes on the wire, so a later change to the rewrite cannot make the map drift. The synthesized structured-output tool is then the entry under `SYNTHESIZED_TOOL_NAME`; that name is reserved, so no user tool can use it. Typed tools and the placeholder give no entry or an empty entry.

The top-level names are the keys of the schema's `properties` object. A schema with no `properties` object gives an empty map. The rewrite already resolves a root `$ref` and merges root `anyOf`/`allOf` variants into `properties` (`schema.rs`, `collapse_combinator`), and it drops a `properties` that sits next to a root combinator. The map follows what the wire schema holds.

Collision check: when two different declared top-level names in one schema have the same stripped form, request build fails with `ModelError::Other`. The message names the tool name (for the synthesized tool: the `ResponseFormat::JsonSchema` `name`), both property names, and says that Nova 1 models remove leading underscores from top-level argument names. Examples: `id` and `_id`, `_x` and `__x`. The keys come from a sorted map, so in a three-way collision the named pair is in sorted order. Tests must not expect declaration order. A collision in any declared tool fails the request, also for a tool that the model does not call. This follows SMA-877.

`ToolChoice::None` returns early in `build_prepared` with empty maps. That is correct: Nova uses `TextHistory`, the request sends no tools, and `forbid_tool_calls` refuses a tool block before it records any block state. `native::build_native` keeps empty maps.

### Matching rule

`ArgNameRestore::restore(input)`:

1. Parse `input` as JSON. If it does not parse, or it is not an object, return `None`.
2. For each key `k` in the object that is **not** a declared top-level name, find the declared name `d` whose stripped form equals the stripped form of `k`. Matching on the stripped form of both sides makes the rule work for any count of removed underscores.
3. Rename `k` to `d` only when `d` exists, `d` starts with `_`, and `d` is not already a key in the object. Rename `k` only when it has fewer leading underscores than `d`, because Nova 1 only removes underscores. When several keys match one `d`, the key with the fewest leading underscores wins.
   If the top-level object has a duplicate member name, do not rewrite it. Return `None`.
4. If no key was renamed, return `None`. The caller then sends the original text.
5. Otherwise build a new object by iterating the entries and replacing the renamed keys, and serialize it. The values stay as raw JSON text (`serde_json::value::RawValue`).

In a renamed object the keys come out sorted, and every value keeps its exact text. For example, `4.50` stays `4.50`. A renamed object is the only case that changes the text. Tests that check key names compare parsed values.

Known ambiguity: JSON Schema allows extra properties by default. With `_id` declared, a returned plain `id` can be a real extra key, and the rule renames it. This is accepted, because Nova 1 cannot send `_id`.

### Stream translator

In the `ContentBlockStart::ToolUse` arm, after the tool name restore, look up the argument map by the declared tool name (for a synthesized block, by `SYNTHESIZED_TOOL_NAME`). A block **holds** its input when the map is not empty. Each block keeps its own buffer in its block state, for real and for synthesized blocks, so interleaved deltas of parallel calls stay apart.

- **Real block, not held:** no change. Deltas go out at once.
- **Real block, held:** append each input delta to the buffer and send nothing. At `ContentBlockStop`, run `restore`, and send one `ToolCallDelta` with the name (if not sent yet) and the renamed input (or the original buffer). If the buffer is empty, send the name with empty args, as `emit_unnamed` does today. Mark the block as flushed.
- **Synthesized block, held:** append each input delta to the buffer and send nothing. At `ContentBlockStop`, run `restore`, and send one `TokenDelta` with the renamed text (or the original buffer). Mark the block as flushed.
- **Late delta after the flush of a held block:** send it at once without a name, as `delta_after_block_stop_carries_no_name` shows for an unheld block today. For a synthesized block, send it as a `TokenDelta`. The core then sees the same text as today.
- Log each rename at `debug` level on target `paigasus::bedrock::stream`, with the tool name only. `ArgNameRestore::restore` returns only the new text, so the log cannot name the keys.

A held call now arrives as one delta at its block stop, after the deltas of other blocks that arrived earlier. The core accumulator is keyed by `call_id` and joins the text at the end, so the agent does not see a difference. A raw stream reader does see it, and the README says so.

### Terminal paths

A held block that did not get its `ContentBlockStop` still has input in its buffer when the stream ends. Today `finish_events` names unnamed tool blocks only before `Finish(ToolCalls)` (the test `net_does_not_fire_for_other_stop_reasons` pins this), and `finish()` sends nothing when no `MessageStop` arrived. Without new rules, a held call would disappear. The new rules:

| # | Path | Behavior |
|---|---|---|
| 1 | Before every `Ok(Finish { .. })`, any reason | Each held real block that got at least one delta and was not flushed sends one `ToolCallDelta` with the name (if not sent yet) and the restored or original buffer, in index order. The core then sees the call, as today. |
| 2 | Before `Finish(ToolCalls)`, a held real block with zero deltas | The existing safety net sends the name with empty args. Before other reasons it sends nothing, so `net_does_not_fire_for_other_stop_reasons` stays valid. |
| 3 | Before every `Ok(Finish { .. })` | A held synthesized block with a non-empty, unflushed buffer sends one `TokenDelta`. |
| 4 | `finish()` with no pending stop reason and no terminal sent (EOF with no `MessageStop`) | Flush rows 1 and 3, but send no `Finish`. The core check "the model stream ended with no finish event and holds tool calls" then still fires. |
| 5 | The both-tools `Err` terminal, a `tool_choice: None` refusal, a transport error, a cancel | Drop the held input. The stream ends with an error or ends on cancel, as today. |

Row 1 runs after `Usage`, which the event contract allows. Under `Length` (`MaxTokens`), a held block with truncated input sends its original text. The core then reports invalid tool arguments, as today. That keeps the failure visible.

### History replay

The stored `Item::ToolCall` now has `_id`, and `request.rs` sends history arguments unchanged. Thus turn 2 sends `{"_id":…}` to Nova 1 for the first time. Before this change the SMA-877 live test replayed `{"id":…}`. The live run checks this new condition.

## Tests

### Fixtures (`tests/provider-stream-conformance/fixtures/bedrock/`)

Copy the four ConverseStream captures with their request bodies, with provenance doc comments in the SMA-877 style (CAPTURED, `converse-stream`, model, region, date and UTC time, size, SHA-256, request file, finding, and that the probe request is not the provider request). Add a guard test for each that decodes the frames and compares them to a table.

Replay tests through a real `BedrockModel` (`build_model_against_id`, as SMA-877 does):

- Nova Pro user-tool capture, model id `eu.amazon.nova-pro-v1:0`, request with the probe schema: the parsed args equal `{"_id":"abc-1","_meta":{"_k":"k1","plain":"p1"},"_tags":[{"_v":"t1"},{"_v":"t2"}],"name__":"Bob"}`.
- The same capture with model id `eu.amazon.nova-2-lite-v1:0`: the keys do not change (`id`, `meta`, `tags`). This shows that the gate is the model id.
- Nova Pro forced capture with `ResponseFormat::JsonSchema` and the probe schema: the `TokenDelta` text parses to the restored object, and the stream ends with `Finish(Stop)`.
- Nova 2 Lite captures: the output keeps `_id`.

These tests check that the maps travel the whole path (`build_prepared`, `PreparedConverse`, `fallback::Sent`, `model.rs`, translator).

### Unit tests: map build

- Nova 1, schema with `_id` and `name`: the map renames `id` and not `name`.
- Collision `id` and `_id`, and `_x` and `__x`: the error names both properties, the tool and the cause. For a `JsonSchema` format, the error names the format name.
- Nested `_k` in an object or array item: not in the map.
- Root `$ref` to a definition with `_id`: found. Root `anyOf` with `_id` in a variant: found. Root combinator with a sibling `properties` that holds `_id`: follows the rewrite (the builder confirms the rewrite output and asserts it).
- Not Nova 1 (Nova 2 Lite, Claude, opaque ARN): empty maps and no collision error.
- `JsonObject`: empty map.

### Unit tests: rename

- `{"id":1}` gives `{"_id":1}`.
- `{"id":1,"_id":2}` gives `None`.
- An undeclared key with no match gives `None`.
- A declared plain key `name` gives `None`.
- `x` for declared `__x` gives `__x`.
- Invalid JSON and a JSON array give `None`.
- `{"meta":{"_k":1}}` gives `{"_meta":{"_k":1}}`.

### Stream tests (`stream.rs`)

- A held block whose input arrives as 3 deltas, with the key split across two deltas (`{"i` + `d":"a` + `bc"}`): one `ToolCallDelta` at block stop, with the restored tool name and `{"_id":"abc"}`.
- A held block whose object needs no rename: the args string is byte-identical to the joined input.
- A block for a tool with an empty map: deltas go out at once, as today.
- Two held blocks for the same tool with interleaved deltas: each call gets its own restored args.
- One held and one unheld block: the unheld block's deltas go out when they arrive, and the held block's single delta goes out at its block stop.
- A held block with zero deltas (a tool whose `_` properties are all optional): one named delta with empty args at block stop.
- A held block with truncated input under `MaxTokens`, with a block stop: the original text goes out, then `Finish(Length)`.
- A late delta after the flush of a held block: it goes out without a name.
- One test per row of the "Terminal paths" table: no block stop then `Finish(ToolCalls)`; no block stop then `Finish(Length)`; held synthesized block with no block stop then `Finish(Stop)`; EOF with no `MessageStop` (call `finish()`: the held input goes out, no `Finish`); the both-tools `Err` (held input dropped).
- A synthesized block with a top-level `_id`: one `TokenDelta` with the renamed JSON, then `Finish(Stop)`.

### Request-build test (`translate/mod.rs`)

A Nova 1 request with a `_id` tool and a `JsonSchema` format with `_id` gives the expected maps in `PreparedConverse`. A collision gives the error.

### Live tests (`tests/live.rs`, `#[ignore]`)

- Change `nova_1_underscore_tool_round_trip` to assert that the turn 1 arguments contain `_id` (today it only prints the result). Turn 2 then replays `_id` to Nova 1.
- Add a structured-output live check with a top-level `_id` property, in the pattern of `structured_output_synthesis` (`live.rs`). Make it unconditional.
- Run both on Nova Pro, Lite, Micro and Nova 2 Lite with exported credentials (`aws configure export-credentials --format env`, profile `maip-dev-admin`, `eu-central-1`). The live run is a merge condition. Record the results in the PR body, as SMA-877 did.

## Documentation

- `crates/paigasus-helikon-providers-bedrock/README.md`, line 98: replace "The provider does not map argument names back. On these models, do not start an argument name with `_`." with the new behavior:
  - Top-level argument names are mapped back. Structured output gets the same map.
  - In a probe, nested names in an object and in array items kept their underscores. (Do not say that the model never changes nested names.)
  - Keys not declared in the top-level `properties` are not restored.
  - A call to a tool with such an argument, and such structured output, arrives as one delta at the block stop.
  - Two top-level names that are equal without their leading underscores fail at request build.
- README line 100 (the opaque-ARN caveat): add "or a top-level argument name" to "do not start a tool name with `_`".
- `docs/book/src/concepts/model-providers.md`, line 278: add one sentence on argument names.
- The Bedrock `CHANGELOG.md` is written by release-plz. No hand edit.

## Release and PR

A `fix(providers)` commit. release-plz gives the Bedrock crate a patch bump and cascades the facade. No hand-bumped version. All new types are `pub(crate)`.

The PR body states the behavior change: on Nova 1, a tool or a `JsonSchema` with two top-level names that are equal without their leading underscores now fails at request build. Before, it was accepted. It also states that such calls now arrive as one delta.

## Left to the builder

- The name of the wrapper type.
- The exact rewrite output for a root combinator with a sibling `properties`, and the matching test assertion.
