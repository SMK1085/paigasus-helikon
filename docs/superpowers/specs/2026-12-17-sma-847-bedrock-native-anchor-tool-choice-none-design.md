# SMA-847: Bedrock native path: send `tool_choice: none` with the anchor

- Linear: [SMA-847](https://linear.app/smaschek/issue/SMA-847/bedrock-native-path-the-model-can-call-the-structured-output-anchor-so)
- Related: SMA-839 (native structured output, PR #379), SMA-833 (`ToolChoice::None`), SMA-844 (typed memory tool), SMA-865 (text and a blank anchor call), SMA-904 (tracing capture in tests), SMA-956 (prefill finding, out of scope)
- Crate: `paigasus-helikon-providers-bedrock`
- Probe: `docs/superpowers/probes/2026-12-17-sma-847-bedrock-anchor-probe.rs`

## 1. Problem

On the native structured-output path, `build_native` adds a `toolConfig`
anchor when three conditions are true: the request has a structured response
format, it sends no user tool, and the history has a tool round. Bedrock needs
a `toolConfig` when the history holds tool blocks.

Today the anchor is the synthesized tool `paigasus_structured_output` with the
target schema, and the request sends no `toolChoice`. Bedrock reads this as
`auto`, so the model can call the anchor. The stream translator then emits the
call's arguments as text (`synthesizing = true`). `outputConfig.textFormat` did
not constrain that text. With `ToolChoice::None`, the call also breaks the
"no tool calls" contract.

## 2. Intent

For a `JsonSchema` response format, the caller must never get final text on
the native path that `outputConfig` did not constrain. Sven approved approach C
(section 5) on 2026-12-17.

`JsonObject` is not in scope. The native path sends no `outputConfig` for
`JsonObject` (`translate/native.rs`, `NativeNotice::JsonObjectAsText`), so all
`JsonObject` text is unconstrained already. Its anchor ("Return a JSON
object.") is the only JSON channel on that path, and it does not change.

## 3. Evidence

### 3.1 Probe

Probe on 2026-12-17, `eu-central-1`, raw SDK `converse` calls (not the provider,
not `converse_stream`). Each request had the history user, `get_balance` call,
result `1234.56 USD`, then one more message:

- Shape A: the user message "Report the balance." (the live test
  `structured_output_finalizing_turn_after_tool_round`).
- Shape R: the earlier assistant answer, then the core repair message
  (`repair_message` in `core/src/loop_state.rs`).

Each request had `outputConfig` with a closed `Balance` schema and 512 output
tokens (4096 with thinking). Variants:

- V0: today. The anchor with the target schema, no `toolChoice`.
- VN: V0 plus `additionalModelRequestFields.tool_choice = {"type": "none"}`.
- VP: the placeholder tool (`placeholder_spec`) in place of the anchor.
- VPN: VP plus `tool_choice: none`.

The first runs checked that `amount` was a number. The confirmation runs
(marked "conf.") checked `amount == 1234.56` and `currency == "USD"`.

| Model | Thinking | V0 anchor calls | VN anchor calls | VP | VPN |
|---|---|---|---|---|---|
| Sonnet 5.5 | off | 0 / 60 | 0 / 60 | 0 / 60 | 0 / 60 |
| Opus 5.5 | off | 1 / 60 | 0 / 60, conf. 0 / 60 | 0 / 60 | 0 / 60 |
| Sonnet 5.5 | adaptive | 0 / 20 | 0 / 20, conf. 0 / 30 | not run | not run |
| Opus 5.5 | adaptive | 0 / 20 | 0 / 20 | not run | not run |
| Haiku 4.5 | enabled, 1024 | 3 / 20; conf. 13 / 60 (A) | 0 / 20; conf. 0 / 60 (A) | not run | not run |

Facts:

- Haiku 4.5 with thinking: V0 gave 16 anchor calls in 80 runs, VN gave 0 in
  80. A one-sided Fisher test gives p < 0.001. This is the population with a
  measured rate.
- Bedrock accepted `tool_choice: none` together with `outputConfig`, and
  together with `thinking` (`adaptive` and `enabled`). No request in the VN or
  VPN cells failed, and no answer was empty.
- Every run that used the text channel gave valid JSON. In the confirmation
  runs, every answer had the exact values.
- Every anchor call in V0 had arguments that matched the schema. The risk is
  real, but the probe saw no wrong data.
- SMA-833 probe P4 supports this: with `tool_choice: none`, Sonnet 5.5 and
  Opus 5.5 gave no `toolUse` on `Converse` and `ConverseStream`, also for an
  adversarial prompt. This suggests that the service enforces `none`.
- SMA-833 probe P7 found that a placeholder tool makes Claude doubt the tool
  history. That is why this design keeps the synthesized tool spec (VN) and
  does not use the placeholder (VPN).

### 3.2 Limits

- The probe called `converse`, not `converse_stream`. Its adaptive thinking
  did not send `block_binding` and the beta header that the provider adds. Its
  history had no reasoning blocks. Shape R used the probe's own repair text
  and message order (tool result, assistant answer, repair message), not the
  exact text that core sends. Section 7 closes these gaps with live tests
  through the provider.
- The core finalizing turn ends with an assistant message. Sonnet 5.5 rejects
  that as a prefill (8 of 8 requests, HTTP 400). This is SMA-956. The probe ran
  that shape only on Sonnet 5.5 without thinking. See section 4.2.

## 4. Scope of the anchor branch

### 4.1 Which handles reach the native path

- The static rule (`rejects_forced_tool_choice`) matches only a Claude Sonnet
  5.5 or Opus 5.5 model id. It reads the family from the model id. The policy
  also needs `supports_forced_tool_choice()` for the configured family. So a
  Sonnet 5.5 id with `.family(Mistral)` or `.family(AmazonNova)` also takes the
  native path, with a non-Anthropic `cfg.family`. The model is still Claude.
- A learned rejection (`fallback.rs`) is recorded only for the Anthropic family.
- `thinking` selects the native path, and the builder refuses thinking for a
  family that is not Anthropic.

So every native request goes to a Claude model. The `tool_choice` field, which
only Anthropic models accept (SMA-833 P4), is valid on every native request.
The field is sent on the anchor branch without a family check.

### 4.2 Which flows reach the anchor branch today

- **Core finalizing turn.** It sends `tools: Vec::new()` and clears
  `tool_choice`. Its history ends with the assistant answer. On Sonnet 5.5
  this fails with the prefill error (SMA-956) before the anchor matters.
- **Core repair turn.** It ends with a user message (shape R). It follows a
  finalizing turn or a malformed first answer.
- **A direct caller** that sends a structured format, no tools and a tool
  history (shape A).

Order with SMA-956: this change does not depend on SMA-956, and it changes
only the `toolConfig` and the additional fields, not the messages. SMA-956
will set the real history shape of the finalizing turn. Its implementation
must re-run the VN probe on that shape. This spec adds that step to the
SMA-956 issue.

## 5. Approaches

- **A. Reject the anchor call.** The translator returns an error when the model
  calls the anchor. Rejected: a thinking handle on Haiku 4.5 calls the anchor
  in about 1 of 5 shape-A turns (16 / 80), so these turns would fail where they
  work today.
- **B. Send the placeholder tool, with no `toolChoice`.** 0 of 120 calls. But
  the model can still call it, the call goes to a tool that core does not know,
  and P7 shows that a placeholder makes Claude doubt the history. Rejected.
- **C. Keep the synthesized tool spec and send `tool_choice: none` (chosen,
  VN).** 0 of 330 calls, on all models and with thinking. The SMA-833 path
  already sends this field. A call that still occurs ends the turn as
  malformed output, so no unconstrained text reaches the caller and core sends
  its repair turn.

## 6. Design

### 6.1 Request (`translate/native.rs::build_native`)

In the anchor branch with a `JsonSchema` response format (a structured format,
no user tool of any kind, and a tool round in the history):

1. Keep the synthesized tool spec as the anchor, as today.
2. Set `additional.tool_choice = Some(AdditionalToolChoice::None)`.
3. Leave `synthesizing` at `false`. The model must not call the anchor, so the
   translator must not turn a call into text.
4. Send no `toolConfig.toolChoice`. Today `ToolChoice::Auto` sends
   `toolChoice: auto`. On this branch the request would then carry `auto` and
   `none` together.

The anchor branch with `JsonObject` does not change: the `JsonObject` anchor,
no `tool_choice` field, `synthesizing = true`.

The branch with a typed tool (`sent_typed`, the placeholder for SMA-844) does
not change.

`ToolChoice::Required` reaches this branch and is still recorded as
`NativeNotice::RequiredOmitted`. On the wire it now becomes `none`, not only
"omitted". The notice text stays; the meaning for the caller is the same: the
model is not forced to call a tool.

`ToolChoice::Tool` cannot reach this branch. `check_tool_name` runs first with
no user tools, and it rejects every name (test
`native_tool_choice_tool_cannot_select_the_anchor`). No change.

### 6.2 Response (`stream.rs`, `fallback.rs`, `model.rs`)

On the anchor branch, a tool call from the model is a protocol violation: the
request sent `tool_choice: none`.

- **Result.** The turn ends with
  `Finish(FinishReason::MalformedOutput(..))`, not with a stream `Err`. The
  translator emits no `ToolCallDelta` for the call, and no text from the
  call's arguments. The raw string names the called tool, for example
  `tool_use of 'paigasus_structured_output' under tool_choice none`. Core
  documents `MalformedOutput` for "a tool call the request did not permit"
  (`core/src/model.rs`). On a finalizing turn, core then sends one repair turn
  (`malformed_error` in `core/src/loop_state.rs`). A stream `Err` would fail
  the run at once.
- **Text before the call.** Text that came before the call is already out as
  `TokenDelta`. The turn still ends with `MalformedOutput`. This is the SMA-865
  shape (valid text, then a blank anchor call). This is a deliberate
  decision: the request forbade the call. On a finalizing turn, a repair turn
  costs one more turn, not the run.
- **Which rule applies.** The translator gets the rule from the request that
  was sent, not from the caller's tool choice. `send_with_fallback` can send a
  forced-path request first and then rebuild it on the native path. So the
  flag travels on `Sent`, in the same way as `synthesizing`. The flag is true
  when the sent request has `output_config` and
  `additional.tool_choice == Some(AdditionalToolChoice::None)`. Only the
  anchor branch makes that pair. The builder may derive it there or add a
  field on `PreparedConverse`.
- **Precedence with the caller's `ToolChoice::None`.** On the anchor branch,
  the anchor rule applies, also when the caller set `ToolChoice::None`. The
  hard error "the model called a tool, but tool_choice is None" stays for the
  SMA-833 path, which has no structured format.
- **Wiring test.** Move the translator construction in `model.rs` into a small
  function, so that a unit test can check which rules it sets for a given
  `Sent` and caller tool choice.

### 6.3 Code that becomes unused

With 6.1, the `JsonSchema` anchor never sets `synthesizing = true`. The
`JsonObject` anchor still does, but it has no `outputConfig`. Then:

- The `warn!` "the model called the structured-output anchor on the native
  path; outputConfig did not constrain this text" in `stream.rs` is wrong for
  `JsonObject` (no `outputConfig` exists) and unreachable for `JsonSchema`.
- The `native` field of `StreamTranslator` and `Sent` has no other reader.

Remove both. SMA-904 capture tests:

- `policy.rs` `note_all_logs_the_pointers_once_per_handle` already tests the
  capture.
- Port `anchor_warn_is_captured_after_another_thread_registers_it` (the
  cross-thread race test) to a `warn!` that a test without capture also
  reaches. One candidate is the safety-net `warn!` near `stream.rs:957`. The
  builder chooses.
- Delete `native_anchor_call_warns_once_and_still_emits_text` and
  `forced_anchor_call_does_not_warn`.
- Update the module doc of `test_tracing.rs` (it names the anchor `warn!`).

### 6.4 Existing tests that change

- `translate/mod.rs`: `snap_native_json_schema_finalizing_turn_anchor`,
  `snap_native_tool_choice_none_json_schema_finalizing_anchor` (it asserts no
  `tool_choice`), `structured_native_none_accepts_a_reserved_name_tool` (it
  asserts default additional fields), and their insta snapshots.
- `translate/typed_tests.rs`:
  `native_none_with_json_schema_after_round_sends_no_typed_tools`.
- `stream.rs`: `native_text_then_blank_anchor_gives_no_braces` (SMA-865). On
  the anchor branch it now asserts `MalformedOutput`. Keep a forced-path
  version if one does not exist.
- `stream.rs`: `typed_memory_call_with_structured_native_request_finishes_with_tool_calls`
  uses `.native(true)`.
- `stream.rs`: `forbid_tool_calls_allows_the_synthesized_anchor`. After the
  change, `synthesizing` and the caller's `None` can still be set together
  only for `JsonObject`. Keep the test and say so in its doc comment.
- The `JsonObject` tests (`snap_native_json_object_finalizing_turn_anchor`,
  `native_json_object_tool_choice_none_keeps_anchor`) must not change. They
  pin that `JsonObject` is out of scope.

### 6.5 Documentation

These edits are required:

- `crates/paigasus-helikon-providers-bedrock/README.md` lines 116 and 176.
- `docs/book/src/concepts/model-providers.md` lines 285-287.
- The doc comment of `build_native` and the anchor comment in it.

Do not edit the SMA-839 spec. This spec replaces its anchor row for
`JsonSchema`. release-plz writes the CHANGELOG entry.

## 7. Tests

- **Request, unit:** for a caller tool choice of absent, `None`, `Auto` and
  `Required`, the native `JsonSchema` request after a tool round with no user
  tools has: one tool, the synthesized spec; no `toolConfig.toolChoice`;
  `additionalModelRequestFields.tool_choice == {"type": "none"}`;
  `synthesizing == false`.
- **Request with thinking, unit:** the additional fields hold the thinking keys
  and `tool_choice: none` together.
- **Request, unchanged cases, unit:** no tool round gives no `toolConfig` and
  no `tool_choice` field. `JsonObject` keeps today's request. The SMA-844
  typed branch gets no `tool_choice: none` from this change.
- **Response, unit:** with the anchor rule on, a call to the reserved name
  gives `Finish(MalformedOutput(..))` whose string names that tool, no
  `ToolCallDelta`, no text from the call, and no `Err`. A call to another name
  (for example `get_balance`) gives the same, with that name. Text before the
  call is emitted, then `MalformedOutput`. Text-only output ends with
  `Finish(Stop)` as before.
- **Precedence, unit:** anchor rule and caller `None` together give
  `MalformedOutput`, not the hard error.
- **Fallback, unit:** a forced request that Bedrock rejects and the provider
  rebuilds on the native anchor branch gives a `Sent` with the anchor rule on.
- **Wiring, unit:** the translator-construction function of 6.2.
- **Live, ignored:**
  - Add a thinking switch to `tests/live.rs` (for example
    `BEDROCK_THINKING=enabled|adaptive`).
  - `structured_output_finalizing_turn_after_tool_round` asserts
    `amount == 1234.56` and `currency == "USD"`, not only a number. Its doc
    comment says that an anchor call now ends as `MalformedOutput`, which the
    test reports as a failure.
  - Add one live test with the repair shape (shape R).
  - Run both before the PR on: Sonnet 5.5 and Opus 5.5 without thinking,
    Sonnet 5.5 with `adaptive`, and Haiku 4.5 with `enabled`. Haiku 4.5 runs
    only with the thinking switch, because only thinking puts it on the
    native path. Record the results in the PR body.

## 8. Accepted risk

If the model calls the anchor in spite of `tool_choice: none`, the turn ends as
`MalformedOutput`. On a finalizing turn, core then sends one repair turn. If the
model calls a tool on the repair turn, the run fails. On a turn that is not a
finalizing turn, the run fails. On `main`, the anchor text went out as text, and
it could pass the repair validation. With this change, an anchor call on the
repair turn fails the run. The probe saw such a call 0 times in 330 VN runs.
For a direct caller of the model, the turn ends with a finish reason that says
what happened, and no text from the call.

## 9. Out of scope

- SMA-956: the finalizing turn ends with an assistant message.
- `JsonObject` on the native path (section 2).
- The forced-tool path. It does not use the anchor.
- The SMA-844 typed branch. With a typed tool, a structured format and a tool
  round, the placeholder fills `toolConfig` and the model can still call it.
  That is the risk of approach B. A follow-up issue records it, if Sven
  agrees.
