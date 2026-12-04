# SMA-877: map Nova 1 tool names back to their declared names

## Intent

Bedrock Nova Pro, Nova Lite and Nova Micro remove all leading underscores from a tool name in a tool call. They keep the trailing underscores. Nova 2 Lite keeps the name unchanged. A user tool named `_x_tool` thus comes back as `x_tool`. The agent loop does not know that name and cannot run the tool.

Today, a worse case also occurs. With the tools `x` and `_x` on Nova 1, a call to `_x` comes back as `x`. The agent runs `x`, and no error occurs.

The fix makes a user tool whose name starts with `_` run on Nova 1 models. It replaces the wrong tool call with an error at request build.

## Evidence (live probe, 2026-11-29, `eu-central-1`, Converse stream, forced `toolChoice`, one tool)

- Nova Pro returned `x_tool` for `_x_tool`, and `a__` for `__a__` (1 call each).
- Nova Pro, Lite and Micro returned `paigasus_structured_output__` for `__paigasus_structured_output__` (11 of 11 calls).
- Nova 2 Lite returned `__paigasus_structured_output__` unchanged (3 of 3).
- The `_x_tool` capture has one `toolUse` block at index 0, one input delta `{"city":"Paris","population":2148271}`, and `stopReason: tool_use`.
- Not tested: Nova Premier (not available in the account), `toolChoice` `auto` or `any`, more than one tool, a second turn that replays the call, and property names that start with `_`. The live test in "Verification" covers these, except Premier.
- The captures are in the SMA-876 session scratchpad (`/private/tmp/claude-501/-Users-smaschek-dev-paigasus-paigasus-helikon/763a2291-155a-4289-a9a1-6d931dcd8e26/scratchpad/sma876/out/`): `24_eu.amazon.nova-pro-v1_0_x_tool_u_1.raw` and `25_eu.amazon.nova-pro-v1_0_a_u_1.raw`, each with a `.request.json`. A reboot can delete them, so the first implementation step copies them into the repo.

## Goals

- On a Nova 1 model, a tool call whose returned name is a declared name without its leading underscores comes out of the stream with the declared name.
- On a Nova 1 model, a tool set where two different declared names are equal after the leading underscores are removed fails at request build. The error names both tools and the cause.
- Structured output keeps the behaviour that it has on `main`.

## Non-goals

- No change to the wire request. The provider sends the declared names unchanged (approach C is rejected).
- No change to other families or to Nova 2.
- No change to the structured-output tool name or its exact match (SMA-876 owns it).
- No map-back for opaque ARNs (application inference profiles, provisioned throughput, custom Nova models) or for the Nova prompt router. The README says so.
- No handling of leading hyphens. No probe showed a change to them.
- No new CI job.

## Anti-goals

- A map-back that can run the wrong tool. A returned name that is declared exactly is never mapped. A map-back happens only when exactly one declared name matches.
- A map-back that changes the synthesized structured-output call.

## Approaches

- A. Reject a leading `_` at build on Nova 1. Smallest, but tools from MCP servers or libraries with such names cannot run on Nova 1.
- **B. Map the returned name back in the stream translator, and reject collisions at build on Nova 1 (chosen by Sven).** The request does not change, and the tool runs. If Nova stops removing underscores, the exact name comes back and the map-back does nothing.
- C. Send an alias with no leading underscores and map the alias back exactly. This does not depend on Nova behaviour, but it changes the specs, the history `toolUse` blocks and the `ToolChoice::Tool` name.

The SMA-876 spec has the anti-goal "a fix that depends on the exact Nova renaming rule (for example, a strip of leading underscores in the translator)". Approach B reverses that anti-goal for user tools only. The synthesized tool keeps its exact match.

## Design

1. **Nova 1 detection (Sven's decision: by model ID only).** A crate-private predicate in `family.rs`, for example `strips_leading_underscores(model_id)`. It is true when `ModelFamily::from_model_id(model_id)` is `AmazonNova` and the model name (the resource ID after any geographic prefix and the `amazon.` segment, lowercased) starts with `nova-pro-v1`, `nova-lite-v1`, `nova-micro-v1` or `nova-premier-v1`. Use the same ARN and prefix handling as `rejects_forced_tool_choice`.
   - True also for the context-length variants (`amazon.nova-pro-v1:0:300k`) and for a foundation-model ARN.
   - False for Nova 2 (`nova-2-…`), `nova-sonic`, `nova-canvas`, a future `nova-pro-v2`, an opaque ARN, and the prompt router (`default-prompt-router/amazon.nova:1`). The router targets are not verified, so it stays out.
   - The predicate reads only the model ID. `.family(...)` does not change it: `amazon.nova-pro-v1:0` with `.family(Mistral)` still gets the map and the check, and an opaque ARN with `.family(AmazonNova)` does not.
   - My call: Nova Premier is in the list although it is not tested. The map does nothing when the name comes back unchanged. The only cost is that a colliding tool set fails on Premier.
2. **One constructor for the check and the map.** A crate-private type, for example `ToolNameRestore`, with one constructor such as `ToolNameRestore::for_request(model_id, generic_names) -> Result<Self, ModelError>`. In one call it:
   - returns an empty value when the predicate is false;
   - checks the declared names. Two **different** declared names whose stripped forms are equal (for example `_x` and `x`, or `_x` and `__x`) give `ModelError::Other`. The message names the first such pair in request order and says that Nova 1 models remove leading underscores from tool names, so the model cannot tell the two tools apart. Equal declared names are skipped here; Bedrock rejects them with its own error.
   - builds the map from the stripped form to the declared name, only for declared names that start with `_`.
   - A name made only of underscores (`_`) has the key `""`. My call: no special case.
3. **Where it runs.** Only in `build_request` (`translate/mod.rs`), on the forced-tool path, after `partition_tools`. `build_native` (Anthropic only) and `apply_tool_choice_none` do not call it, and they give an empty map. On the `ToolChoice::None` text-history path, no tools are sent and tool calls are refused.
4. **How the map gets to the translator.** `PreparedConverse` carries the map. `to_wire_json` does not include it, so no insta snapshot changes. In both branches of `send_with_fallback` (`fallback.rs`), take the map out of the `PreparedConverse` that is sent, before `send`, and put it in `Sent`. In `invoke` (`model.rs`), give it to a new `StreamTranslator` builder method, like `.native()` and `.forbid_tool_calls()`.
5. **Translator.** In the `ContentBlockStart::ToolUse` arm:
   - First, the synthesized exact-match check runs on the returned name, as on `main`.
   - Only for a block that is not synthesized: if the map holds the returned name, replace it with the declared name and emit a `tracing::debug!` that names both. Then the `forbid_tool_calls` and real-tool logic runs with the restored name, so `first_real_tool_name` and the error texts name the declared tool.
   - Reason for the order: a user tool `_paigasus_structured_output` is valid (`partition_tools` reserves only the exact names). Its stripped form equals the synthesized name. If the map ran first, every structured-output request with that tool set would fail. With the synthesized check first, the behaviour is the same as on `main`.
   - The collision check rejects a stripped form that equals another declared name, so an exact declared name is never a map key.

## Tests

- **Fixtures first.** Copy captures 24 and 25 and their request files into `tests/provider-stream-conformance/fixtures/bedrock/` (names for example `nova_pro_underscore_tool.raw` and `nova_pro_double_underscore_tool.raw`). Record the size and SHA-256. Check them for secrets: the `p` fields are AWS padding, the `toolUseId` is random, and the request holds no account data.
- `family.rs`: the predicate is true for Nova Pro, Lite, Micro and Premier v1, with the `us.`, `eu.`, `apac.`, `us-gov.` prefixes, the context-length variants, a foundation-model ARN and an uppercase ID. It is false for Nova 2 Lite (with `global.`), `nova-sonic`, `nova-canvas`, `nova-pro-v2`, Titan, Claude, the Nova prompt router ARN, an opaque ARN and an empty string.
- `ToolNameRestore`: a collision on a Nova 1 ID fails and the error names both tools; three colliding names give the first pair; equal declared names do not give this error; the same sets on Nova 2 and Claude give an empty value; `__a__` gives the key `a__` (all leading underscores removed, trailing ones kept).
- Request build: `_x_tool` alone builds on Nova 1, and the request still sends `_x_tool`. `ToolChoice::Tool { name: "_x_tool" }` on Nova 1 sends `toolChoice.tool.name == "_x_tool"`. `amazon.nova-pro-v1:0` with `.family(Mistral)` still fails on a collision.
- `stream.rs`:
  - map `{x_tool → _x_tool}`: a returned `x_tool` gives a tool call named `_x_tool`;
  - empty map: `x_tool` stays `x_tool`; a returned exact `_x_tool` stays `_x_tool`;
  - a block with a mapped name and no input delta (a zero-argument tool) gives the declared name on the block-stop path and on the finish safety net;
  - synthesizing, map `{paigasus_structured_output → _paigasus_structured_output}`, returned `paigasus_structured_output`: `TokenDelta`s and `Finish { Stop }`;
  - synthesizing, map `{x → _x}`, returned `x`: the error names `_x`;
  - the SMA-876 test `a_renamed_synthesized_tool_is_a_real_tool_and_the_error_names_it` stays unchanged (empty map).
- Conformance (`tests/provider-stream-conformance/tests/conformance.rs`, use `build_model_against_id`): a readable `(event, payload)` table and a guard test per fixture, as for the SMA-876 fixture. Replay capture 24 through a real `BedrockModel` with `eu.amazon.nova-pro-v1:0` and a tool `_x_tool`: one tool call named `_x_tool`, the arguments `{"city":"Paris","population":2148271}`, and `Finish { ToolCalls }`. Replay the same capture with `eu.amazon.nova-2-lite-v1:0`: the name stays `x_tool`. Replay capture 25 with `__a__`: the name is `__a__`. The doc comments record the provenance (CAPTURED, endpoint, profile, region, date and time in UTC, size, SHA-256, the request file, and that the probe request is not the provider request).

## Docs

- Bedrock crate `README.md`: one paragraph. On Nova Pro, Lite, Micro and Premier (v1), the provider maps a tool name that the model returns without its leading underscores back to the declared name. Two tool names that are equal without leading underscores are rejected at request build. The README claims only what the probes and the live test showed.
- README line 88 and the rustdoc of `BedrockModelBuilder::family` (`builder.rs`): add, in the pattern of README line 94, that the Nova 1 tool-name map-back reads the model ID. An opaque ARN (an application inference profile, provisioned throughput, a custom Nova model) does not contain the model name, so the map-back does not apply. On such a profile, do not start a tool name with `_`.
- mdBook `docs/book/src/concepts/model-providers.md`, Bedrock section: one sentence about the map-back and the collision error, with a link to the crate README.
- No CHANGELOG edit. release-plz writes it.

## Verification

- All CI gates from `CLAUDE.md` pass locally.
- **Condition for the merge:** a new `#[ignore]` live test in `crates/paigasus-helikon-providers-bedrock/tests/live.rs`. Two turns with `ToolChoice::Auto` and two tools: `_x_tool` with a property `_id`, and a second tool with no leading underscore. Turn 1 must give a tool call named `_x_tool`. The test records whether the arguments keep `_id`. Turn 2 replays the call and a tool result and must give a final text answer. Run it on `eu.amazon.nova-pro-v1:0`, `eu.amazon.nova-lite-v1:0` and `eu.amazon.nova-micro-v1:0`, and record the results in the PR body. If Nova also strips `_id`, stop and report to Sven before the merge: that is a separate defect.

## Release

No hand-bumped version. Commit and PR title scope: `providers` (`fix(providers): SMA-877 map …`). release-plz gives a patch bump and a facade cascade. A tool set that collides on Nova 1 was accepted before and now fails at build. The reason: before, a call to `_x` ran `x` with no error. The PR body states this change in behaviour and the reason.

## Left to the builder

- The names of the predicate, the type, its constructor and the translator method.
- The field names in `PreparedConverse` and `Sent`.
- The fixture file names.
