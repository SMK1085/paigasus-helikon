# SMA-876: a structured-output tool name that Nova keeps

## Intent

Structured output on Bedrock Nova Pro, Nova Lite and Nova Micro fails. This applies to `ResponseFormat::JsonSchema` and to `ResponseFormat::JsonObject`: both synthesize a forced tool on Nova (`translate/response_format.rs`). The provider forces a tool named `__paigasus_structured_output__`. These models return the tool call with the name `paigasus_structured_output__`. The stream translator (`crates/paigasus-helikon-providers-bedrock/src/stream.rs`, the `ContentBlockStart::ToolUse` arm) marks a block as synthesized only on an exact name match. It thus records a real tool call, and at the `tool_use` stop it returns `ModelError::Other` with the false message "model fired both a real tool and the synthesized output tool".

The fix makes structured output on these models end with `Finish { Stop }` and the JSON as text.

## Evidence (live probe, 2026-11-29, `eu-central-1`, Converse stream)

The probe sent hand-built requests: one forced tool, `toolChoice: {"tool": {"name": <name>}}`, schema `{city: string, population: integer}`. All 28 calls returned HTTP 200. The returned names were checked by a grep of each raw capture.

| Model | `__paigasus_structured_output__` returns | `paigasus_structured_output` returns |
|---|---|---|
| `eu.amazon.nova-pro-v1:0` | `paigasus_structured_output__` (3 of 3, and 2 of 2 in SMA-873) | unchanged (3 of 3) |
| `eu.amazon.nova-lite-v1:0` | `paigasus_structured_output__` (3 of 3) | unchanged (3 of 3) |
| `eu.amazon.nova-micro-v1:0` | `paigasus_structured_output__` (3 of 3) | unchanged (3 of 3) |
| `eu.amazon.nova-2-lite-v1:0` | unchanged (3 of 3) | unchanged (3 of 3) |
| `eu.anthropic.claude-sonnet-4-6` | not sent | unchanged (1 of 1) |
| `mistral.devstral-2-123b` | not sent | unchanged (1 of 1) |

- Nova Pro also changed `_x_tool` to `x_tool` and `__a__` to `a__` (1 call each). Thus Nova 1 models remove all leading underscores and keep trailing underscores.
- Each of the 12 Nova captures with the new name holds exactly one content block (a `toolUse` block at index 0), no text delta, and `stopReason: tool_use`.
- Nova Premier is not available in the account and is not tested.
- The Devstral call stopped with `end_turn`, not `tool_use`. That is out of scope here (see "Follow-ups").

The probe requests are not the requests that the provider sends. The provider uses a different tool description, the Nova schema rewrite and the caller's inference config. The live check in "Verification" closes this gap.

## Goals

- `JsonSchema` and `JsonObject` structured output work on Nova Pro, Nova Lite, Nova Micro and Nova 2 Lite.
- One reserved name for every Bedrock model family.
- A fixture test replays a CAPTURED Nova Pro stream through the real `BedrockModel`.
- When the model calls a different tool than the forced one, the error names the tool that came back.

## Non-goals

- No change to the direct Anthropic provider (`paigasus-helikon-providers-anthropic`). The Anthropic API keeps the name, and that crate has its own constant. It does not start to reserve the new name.
- No change to stop-reason handling (SMA-870 owns it).
- No new live CI job for Nova.
- No structural rule such as "with no user tools, any tool block is the output". The exact name match stays.

## Anti-goals

- A fix that depends on the exact Nova renaming rule (for example, a strip of leading underscores in the translator).

## Approaches

- **A. Change the reserved name to `paigasus_structured_output` (chosen by Sven).** It removes the cause. The probe shows that the name comes back unchanged on every tested family.
- B. Keep the name and also accept the stripped form in the translator. It is smaller and the request does not change, but it depends on a Nova quirk, and the stripped name must also become reserved.
- C. Both. The strip does nothing for a name with no leading underscores, so this adds no value.

## Compatibility

No compatibility shim is necessary, for these reasons:

- The request build and the stream translation run in the same `invoke` call (`model.rs`). A request with the old name and a translator with the new name cannot meet.
- A synthesized call becomes text (`stream.rs`, the synthesized delta arm). Stored sessions hold that text, not the tool name.
- A stream error ends the run with `RunFailed` and stores no turn (`paigasus-helikon-core/src/agent.rs`).
- History tool names are not checked against the reserved name. `request.rs` passes them through, and `tool_choice_none.rs` derives specs from them with no reserved-name check.
- The old name can reach a stored history by one route only: a model call to the placeholder in a turn that does not synthesize. A replay of that history is safe, because Converse accepts a `toolUse` with no matching spec (SMA-833 spec, P7).

## Design

1. **The constant.** In `crates/paigasus-helikon-providers-bedrock/src/translate/tools.rs`, set `SYNTHESIZED_TOOL_NAME` to `"paigasus_structured_output"`. The constant is crate-private (`mod translate` is private), so no public API changes. These users of the constant follow automatically, and each one changes the wire for every family, Claude included:
   - the forced `toolChoice` and the synthesized `toolSpec` (`response_format.rs`),
   - the placeholder spec (`placeholder_spec`),
   - the native `outputConfig` anchor (`native.rs`),
   - `AdditionalToolChoice::Synthesized` for typed tools (`translate/mod.rs`, `additional.rs`),
   - the stream translator match (`stream.rs`).
2. **Reserve both names.** Add `LEGACY_SYNTHESIZED_TOOL_NAME = "__paigasus_structured_output__"`. `partition_tools` rejects a user tool with either name. The reason: the Anthropic provider still reserves the old name, and older Bedrock docs name it as reserved. The error message prints `def.name`, so it names the name that hit. The translator does not match the legacy name. The reserved-name check runs only where it runs today, when the provider sends the tools. The tests `structured_native_none_accepts_a_reserved_name_tool`, `none_without_round_accepts_a_reserved_name_tool_on_the_forced_path` and `native_none_structured_reserved_name_does_not_fail` keep that behaviour.
3. **A true error message.** The translator stores the name of the first real tool block. At a `tool_use` stop in synthesis mode with `real_tool_fired`:
   - If `synthesized_block_index` is `None`, return "the model called tool '<name>' instead of the structured-output tool 'paigasus_structured_output'".
   - If both blocks occurred, keep the "both" message, with the constant in place of the hard-coded name.
4. **Replace every old-name literal in the Bedrock crate.** Use the constant where the code can.
   - `stream.rs`: the doc comments on `StreamTranslator` and `new`, and the error text.
   - `translate/tools.rs`: the doc comment on the constant, the `partition_tools` doc and the error text.
   - `translate/mod.rs` and `translate/native.rs`: the doc comments and the test literals in `translate/mod.rs`.
   - `translate/tool_choice_none.rs`: the test at line 373 (`typed_only_memory_history_gives_placeholder_and_none`) compares the placeholder name with the old literal. Change it to the constant. The tests at lines 340/342 (`claude_accepts_reserved_name_from_history`) and 351 (`claude_rejects_reserved_user_tool_name`) and 449 must test the current reserved name. Change them to the constant, and add a legacy-name case for 351.
   - The ten insta snapshots in `src/translate/snapshots/` that hold the old name: `tests__snap_forced_path_kept_on_haiku_5_5`, `tests__snap_forced_path_kept_on_sonnet_5`, `tests__snap_structured_output_json_schema_on_claude_synthesizes`, `tests__snap_native_json_object_finalizing_turn_anchor`, `tests__snap_native_json_schema_finalizing_turn_anchor`, `tests__snap_native_tool_choice_none_json_schema_finalizing_anchor`, `typed_tests__snap_typed_structured_output`, `typed_tests__snap_typed_only_tool_round_adds_placeholder`, `typed_tests__snap_typed_none_after_tool_round`, `typed_tests__snap_native_typed_json_schema_after_memory_round`. The only permitted diff in each snapshot is the name string. Review each diff before you accept it.
   - After the change, `git grep "__paigasus_structured_output__" crates/paigasus-helikon-providers-bedrock` finds only the legacy constant, its tests and the README sentence about the legacy name.
5. **Fixture.** Commit the Nova Pro capture `03_eu.amazon.nova-pro-v1_0_paigasus_structured_output_n_1.raw` (the first of the three new-name Nova Pro calls) as `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_structured_output.raw`, and its request as `nova_pro_structured_output.request.json`. Follow the `zero_arg_tool_call` pattern:
   - an inline `(event, payload)` table (`NOVA_PRO_SO_EVENTS`) that a reviewer can read, because `.gitattributes` marks `fixtures/bedrock/**` as binary,
   - a guard test that decodes the `.raw` file with `decode_frames` and compares it with the table.
6. **Fixture test.** A standalone `#[tokio::test]` in `mod bedrock` of `tests/provider-stream-conformance/tests/conformance.rs`, next to `zero_arg_events_are_the_capture_frames`. It is not a new `Scenario`, because a new `Scenario` changes every subject. The test serves the table frames to a real `BedrockModel` with model id `eu.amazon.nova-pro-v1:0` and `ResponseFormat::JsonSchema` with the probe schema. `build_model_against` hard-codes a Claude model id. Give it a model-id parameter, or add a sibling helper. Do not change its twin in `src/eventstream.rs` unless that is necessary; if you change one, change both ("Change both, or neither"). The test asserts:
   - the text deltas join to the captured JSON input, and the text parses as JSON,
   - no `ToolCallDelta` comes out,
   - the stream ends with `Finish { Stop }`.
   The test does not assert on the request body. `PacedServer` records only headers, and its doc forbids body capture. The unit test `assert_forced_path_kept` and the snapshots pin the request name. If the request named a different tool, the captured block would be a real tool call, and the assertions above would fail.
7. **Provenance.** The doc comment of the test records, as at the `zero_arg_tool_call` guard:
   - CAPTURED, the Bedrock Runtime `converse-stream` endpoint, the inference profile `eu.amazon.nova-pro-v1:0`, region `eu-central-1`, the date and the time in UTC, the size in bytes and the SHA-256 of the `.raw` file, and the request file.
   - That the probe request is not the request that the provider sends (the tool description differs, and the provider applies the Nova schema rewrite and its inference config).
   - Two separate edit records. The `.raw` file: Removed, Added and Changed are all "nothing". The served script: Changed is the header order, the prelude and the CRCs (frames are encoded again by `frame_raw`). The payload bytes are unchanged.
   - Before the commit, check the capture for secrets. Its `p` fields are AWS padding, and its `toolUseId` is random. The request holds no account data.
8. **Unit tests in `stream.rs`.**
   - A synthesizing translator that gets `paigasus_structured_output__` (the form that Nova 1 sends for the legacy name) treats it as a real tool, and the error names `paigasus_structured_output__`. This pins the exact name match. Approach B is rejected on purpose.
   - The same for the legacy name `__paigasus_structured_output__`: it is a real tool to the translator.
   - A block with the new name followed by a real tool block still gives the "both" message.
9. **Tests in `tools.rs`.** Add legacy-name cases next to `reserved_name_returns_error` and `reserved_name_is_rejected_for_a_typed_tool`. Assert that the error names the name that hit.
10. **Docs.** In `crates/paigasus-helikon-providers-bedrock/README.md`:
    - The placeholder sentence (line 156) names the new name.
    - The "Structured output and the schema rewriter" section (line 100) names the reserved tool `paigasus_structured_output`. It says that a user tool with that name, or with the legacy name `__paigasus_structured_output__`, is rejected when the provider sends the tools. It does not say "always".
    Search `docs/book/src/` for the name; the search on 2026-11-29 found no match. Do not edit the CHANGELOG: release-plz writes the entry from the squashed commit title, as for SMA-870 (PR #410).

## Verification

- All CI gates from CLAUDE.md pass locally.
- Before the merge, run the `#[ignore]` live test `structured_output_synthesis` (`crates/paigasus-helikon-providers-bedrock/tests/live.rs`) with `BEDROCK_MODEL_ID` set to each of `eu.amazon.nova-pro-v1:0`, `eu.amazon.nova-lite-v1:0`, `eu.amazon.nova-micro-v1:0` and `eu.amazon.nova-2-lite-v1:0`. This test parses the text as JSON. Also run `structured_output_finalizing_turn_after_tool_round` (`tests/live.rs`) once on a Claude Sonnet 5.5 profile, because the native anchor name changes for Claude. Record the results in the PR body. These runs use the developer's AWS profile and are not CI gates.

## Release

The PR does not hand-bump versions. The commit and the PR title use the scope `providers`: `fix(providers): SMA-876 <lowercase verb> ...`. The scope `providers-bedrock` is not in `.versionrc` or `pr-title.yml`, and earlier Bedrock fixes (SMA-863, SMA-844, SMA-833) used `providers`. release-plz gives the crate a patch bump and cascades the facade. A user tool named `paigasus_structured_output` was valid before and is now rejected. That is a change in behaviour, but the API does not change, and `cargo-semver-checks` does not see it. The PR body and the README state it.

## Follow-ups (not in this PR)

- Nova 1 models remove leading underscores from every tool name. A user tool whose name starts with `_` thus comes back with a name that the agent loop does not know. This needs its own Linear issue.
- `mistral.devstral-2-123b` returned a correct forced tool call with `stopReason: end_turn`. In a turn that is not synthesis, the translator then ends with `Finish { Stop }` and not `ToolCalls`. This needs its own Linear issue, to check what the core does with tool calls under a `Stop` finish.

## Left to the builder

- The exact helper names in the conformance crate.
- Whether `build_model_against` gets a parameter or a sibling helper.
