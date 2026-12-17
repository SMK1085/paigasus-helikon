# SMA-847 Bedrock native anchor tool_choice none Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** On the Bedrock native path, the `JsonSchema` anchor request sends `tool_choice: none`. A tool call that still occurs ends the turn as `Finish(MalformedOutput)`, with no text from the call.

**Architecture:** `build_native` marks the `JsonSchema` anchor branch with `additional.tool_choice = Some(AdditionalToolChoice::None)` and leaves `synthesizing` at `false`. `send_with_fallback` derives an `anchor_tool_choice_none` flag from the request that it actually sent and puts it on `Sent`. A new `translator_for` function in `model.rs` gives the flag to `StreamTranslator`, which turns a tool call into `MalformedOutput` before the caller's `ToolChoice::None` rule applies.

**Tech Stack:** Rust (MSRV 1.94), `aws-sdk-bedrockruntime`, `insta` snapshots (no `cargo-insta` binary on this host: use `INSTA_UPDATE=always`), `tracing`, ignored live tests against Bedrock `eu-central-1`.

**Spec:** docs/superpowers/specs/2026-12-17-sma-847-bedrock-native-anchor-tool-choice-none-design.md

**Public API / semver:** No public item changes. `StreamTranslator` is `pub` but lives in the private module `stream` (`src/lib.rs:88`), and its `native` builder is `pub(crate)`. `Sent` and `PreparedConverse` are `pub(crate)`. The change is a behavior change only (wire field plus a new finish reason for a call that the request forbids). release-plz gives a patch bump and the facade cascade. Do not hand-bump a version. Do not edit the CHANGELOG.

## Global Constraints

- Worktree: `/Users/smaschek/dev/paigasus/helikon-sma-847`. Start every Bash command with `cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1`. Use absolute paths with Read, Edit and Write.
- Do not run git commands that move HEAD or change the branch (no checkout, switch, reset, rebase, merge, stash).
- Wire value on the `JsonSchema` anchor branch: `additionalModelRequestFields.tool_choice == {"type": "none"}`, no `toolConfig.toolChoice`, one tool `paigasus_structured_output`, `synthesizing == false`.
- `JsonObject` anchor: no change (anchor tool, no `tool_choice` field, `synthesizing == true`).
- SMA-844 typed branch (`sent_typed`, placeholder tool): no change.
- The flag rule: `anchor_tool_choice_none == output_config.is_some() && additional.tool_choice == Some(AdditionalToolChoice::None)`.
- Finish reason string, exact: `tool_use of '<name>' under tool_choice none`, where `<name>` is the tool name that the model returned.
- The hard error text `the model called a tool, but tool_choice is None` stays for the SMA-833 path (no structured format).
- Every `tracing` macro has `target:` (for this crate, `"paigasus::bedrock::stream"` or `"paigasus::bedrock::translate"`). The `paigasus-helikon-workspace-lints` package enforces it.
- Commit format: `<type>(providers): SMA-847 <lowercase message>`. `.versionrc` has no `providers-bedrock` scope, and recent bedrock commits use `providers`. Body ends with a blank line, then `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Stage explicit paths only. Never `git add -A` or `git add .` (`.env` is not ignored).
- Run `cargo fmt --all` before each commit.
- Snapshot update: `INSTA_UPDATE=always cargo test -p paigasus-helikon-providers-bedrock <filter>`. Then read `git diff -- '*.snap'` and make sure no `*.snap.new` file is left.
- Write docs and comments in ASD-STE100 style: short sentences, active voice.

## Review Focus

1. **Fallback path.** A forced request that Bedrock rejects is rebuilt on the native anchor branch. The flag must come from the second (sent) request, not the first. A forced request that succeeds must give `false`. Test: Task 1, `fallback_sent_carries_the_anchor_rule_of_the_native_request` and `forced_sent_has_no_anchor_rule`.
2. **Precedence with the caller's `ToolChoice::None`.** With both rules on, a tool call must give `MalformedOutput`, not the hard error. With a structured format, `ToolChoice::None` and no tool round, no anchor goes out, so the flag is `false` and the hard error stays. Tests: Task 2, `anchor_rule_wins_over_forbid_tool_calls`; Task 1, `native_json_schema_none_without_round_has_no_anchor_rule`; Task 2, `translator_for_sets_the_rules_of_the_sent_request`.
3. **Event order and the terminal contract.** `Usage` must come before `Finish(MalformedOutput)` for both `MessageStop`-first and `Metadata`-first orders. The forbidden call's deltas and block stop emit nothing. Text after the call is dropped. EOF without `MessageStop` gives no `Finish`. Tests: Task 2, the `anchor_rule_*` tests and the new mode in `every_short_sequence_keeps_the_contract`.
4. **Thinking and the family override.** `build_request` sets `additional.reasoning` after `build_native`. It must keep `tool_choice`. A Sonnet 5.5 id with `.family(Mistral)` still reaches the anchor branch and must still send the field (spec 4.1). Tests: Task 1, `native_anchor_keeps_tool_choice_none_with_thinking` and `native_anchor_sends_tool_choice_none_with_a_family_override`.
5. **`ToolChoice::Auto` on the anchor branch.** Today `Auto` sends `toolChoice: auto`. The request must not carry `auto` and `none` together. `Required` must still record `NativeNotice::RequiredOmitted`. Test: Task 1, `native_json_schema_anchor_sends_tool_choice_none_for_every_caller_choice`.

---

## Task 1: Request side and the `Sent` flag

**Files:**

- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/native.rs` (doc comment lines 28-50; anchor branch lines 125-141; tool-choice match lines 143-166; imports lines 8-26)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs` (`impl PreparedConverse` lines 70-80; tests near lines 1786-1798, 1893-1908, 2299-2312; helpers `sonnet55_cfg` line 737, `none_choice_of` line 741, `tool_round_history` line 1712, `transaction_format` line 1680, `tool_names` line 1732, `haiku55_cfg` line 2157)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/typed_tests.rs` (lines 437-446)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/fallback.rs` (`Sent` lines 31-43; `send_with_fallback` lines 66-114; tests after line 369)
- Modify snapshots: `crates/paigasus-helikon-providers-bedrock/src/translate/snapshots/paigasus_helikon_providers_bedrock__translate__tests__snap_native_json_schema_finalizing_turn_anchor.snap` and `..._snap_native_tool_choice_none_json_schema_finalizing_anchor.snap`
- Add to git: the spec, the probe, this plan

**Interfaces:**

- Consumes: `AdditionalToolChoice::None` (`translate/additional.rs:15`), `has_tool_round`, `synthesize`.
- Produces: `impl PreparedConverse { pub(crate) fn anchor_tool_choice_none(&self) -> bool }`. New field `Sent::anchor_tool_choice_none: bool`. Keep `Sent::native` in this task, so `model.rs` still compiles. Task 3 removes it.

- [ ] **Step 1: Write the failing request tests** in the `tests` module of `translate/mod.rs`, near the native anchor tests.

```rust
#[test]
fn native_json_schema_anchor_sends_tool_choice_none_for_every_caller_choice() {
    for choice in [None, Some(ToolChoice::None), Some(ToolChoice::Auto), Some(ToolChoice::Required)] {
        let mut req = ModelRequest::new();
        req.messages = tool_round_history();
        req.model_settings.response_format = Some(transaction_format());
        req.model_settings.tool_choice = choice.clone();
        let p = build(&sonnet55_cfg(), &req).unwrap();
        let w = to_wire_json(&p);
        assert_eq!(tool_names(&w), vec![SYNTHESIZED_TOOL_NAME.to_owned()], "{choice:?}");
        assert!(w["toolConfig"]["toolChoice"].is_null(), "{choice:?}");
        assert_eq!(w["additionalModelRequestFields"]["tool_choice"], json!({"type": "none"}), "{choice:?}");
        assert!(!p.synthesizing, "{choice:?}");
        assert!(p.anchor_tool_choice_none(), "{choice:?}");
        if choice == Some(ToolChoice::Required) {
            assert_eq!(p.notices, vec![NativeNotice::RequiredOmitted]);
        }
    }
}

#[test]
fn native_anchor_keeps_tool_choice_none_with_thinking() {
    // adaptive on Sonnet 5.5, and enabled(1024) on Haiku 4.5 (native through thinking)
    for (id, t) in [
        ("global.anthropic.claude-sonnet-5-5", ExtendedThinking::Adaptive),
        ("anthropic.claude-haiku-4-5-20251001-v1:0", ExtendedThinking::Enabled { budget_tokens: 1024 }),
    ] {
        let mut cfg = make_cfg(id);
        cfg.reasoning.thinking = t;
        // request: tool_round_history() + transaction_format(), no tools
        let f = &to_wire_json(&build(&cfg, &req).unwrap())["additionalModelRequestFields"];
        assert_eq!(f["tool_choice"], json!({"type": "none"}), "{id}");
        assert!(f["thinking"].is_object(), "{id}");
    }
}

#[test]
fn native_anchor_sends_tool_choice_none_with_a_family_override() {
    let mut cfg = sonnet55_cfg();
    cfg.family = ModelFamily::Mistral;
    // request: tool_round_history() + transaction_format()
    let p = build_request(&cfg, &req, OutputPath::Native).unwrap();
    assert!(none_choice_of(&p));
    assert!(p.anchor_tool_choice_none());
}

#[test]
fn native_json_schema_none_without_round_has_no_anchor_rule() {
    // user_text("hi"), transaction_format(), ToolChoice::None, tools = [get_balance_tool()]
    let p = build(&sonnet55_cfg(), &req).unwrap();
    assert!(p.tool_config.is_none());
    assert!(!none_choice_of(&p));
    assert!(!p.anchor_tool_choice_none());
}

#[test]
fn json_object_anchor_has_no_anchor_rule() {
    // tool_round_history() + ResponseFormat::JsonObject
    let p = build(&sonnet55_cfg(), &req).unwrap();
    assert!(p.synthesizing);
    assert!(!none_choice_of(&p));
    assert!(!p.anchor_tool_choice_none());
}
```

Use full paths if the test module does not import a name: `crate::settings::ExtendedThinking`, `crate::family::ModelFamily`, `crate::policy::OutputPath`.

Add in `typed_tests.rs`, after line 446:

```rust
#[test]
fn native_typed_placeholder_branch_has_no_anchor_rule() {
    let mut req = round(vec![memory_tool()]);
    req.model_settings.response_format = Some(schema_format());
    let p = native(&cfg(NATIVE_ID), &req).unwrap();
    assert!(!p.anchor_tool_choice_none());
    assert_ne!(to_wire_json(&p)["additionalModelRequestFields"]["tool_choice"], json!({"type": "none"}));
}
```

- [ ] **Step 2: Write the failing fallback tests** in `fallback.rs` `tests`. Add a helper `tool_round_transaction_request()`: user "What is my balance?", assistant `ToolUse` `get_balance` (`tu_1`), `ToolResult` `tu_1` "1234.56 USD", the Transaction schema, no tools.

```rust
#[test]
fn fallback_sent_carries_the_anchor_rule_of_the_native_request() {
    let cfg = offline_config(CLAUDE);
    let policy = ForcedChoicePolicy::without_static_rule(ModelFamily::Anthropic);
    let (res, wires) = drive(&policy, &cfg, &tool_round_transaction_request(), vec![Err(rejected()), Ok(())]);
    assert_forced(&wires[0]);
    assert_eq!(wires[1]["additionalModelRequestFields"]["tool_choice"], json!({"type": "none"}));
    let sent = res.expect("the fallback send succeeds");
    assert!(sent.anchor_tool_choice_none);
    assert!(!sent.synthesizing);
}

#[test]
fn forced_sent_has_no_anchor_rule() {
    let cfg = offline_config(CLAUDE);
    let policy = ForcedChoicePolicy::without_static_rule(ModelFamily::Anthropic);
    let (res, _) = drive(&policy, &cfg, &tool_round_transaction_request(), vec![Ok(())]);
    let sent = res.unwrap();
    assert!(!sent.anchor_tool_choice_none);
    assert!(sent.synthesizing);
}
```

`assert_native` (line 225) asserts `toolConfig` is null. Do not use it for the anchor request: the anchor request has a `toolConfig`.

- [ ] **Step 3: Run the tests and see them fail.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo test -p paigasus-helikon-providers-bedrock --lib 2>&1 | grep -E "^error" | head -20
```

Expected: a compile error, `no method named 'anchor_tool_choice_none'` and `no field 'anchor_tool_choice_none' on type 'Sent<()>'`.

- [ ] **Step 4: Implement.**
  - `translate/mod.rs`: add `pub(crate) fn anchor_tool_choice_none(&self) -> bool` to `impl PreparedConverse`. Body: `self.output_config.is_some() && self.additional.tool_choice == Some(AdditionalToolChoice::None)`. Doc: only the native `JsonSchema` anchor branch makes this pair.
  - `native.rs` anchor branch: when `synthesize(..)?.tool` gives an anchor, push it. Then, if `rf` is `Some(ResponseFormat::JsonSchema { .. })`, set `additional.tool_choice = Some(AdditionalToolChoice::None)` and a local `anchor_none = true`. Otherwise (`JsonObject`) set `synthesizing = true`, as today.
  - `native.rs` tool-choice match: change the `Auto` arm guard to `Some(ToolChoice::Auto) if sent_typed || anchor_none => None`. Keep the `Required` arm as it is (it still pushes `RequiredOmitted`).
  - `native.rs` docs: replace the last bullet of the `build_native` doc. New text: after a tool round with no user tools, the synthesized tool goes as a `toolConfig` anchor. For `JsonSchema` the request also sends `tool_choice: none` in `additionalModelRequestFields` and no `toolChoice`. For `JsonObject` it sends no tool choice. Update the anchor comment at line 129 in the same way.
  - `fallback.rs`: add field `/// `true` when the sent request is the native `JsonSchema` anchor request with `tool_choice: none`. pub(crate) anchor_tool_choice_none: bool`. Set it from `first.anchor_tool_choice_none()` and from `second.anchor_tool_choice_none()`, next to `synthesizing`.
  - `model.rs` line 152: add `..` to the `Sent { .. }` pattern if the compiler needs it. Do not use the field yet.

- [ ] **Step 5: Update the existing tests that now fail (spec 6.4).**
  - `snap_native_json_schema_finalizing_turn_anchor`: `assert!(!p.synthesizing)`, add `assert!(none_choice_of(&p))`.
  - `snap_native_tool_choice_none_json_schema_finalizing_anchor`: `assert!(!p.synthesizing)`, `assert!(none_choice_of(&p))` (replaces `!none_choice_of`).
  - `structured_native_none_accepts_a_reserved_name_tool`: replace `assert_eq!(p.additional, AdditionalFields::default())` with `assert_eq!(p.additional, AdditionalFields { tool_choice: Some(AdditionalToolChoice::None), ..Default::default() })`.
  - `typed_tests.rs` `native_none_with_json_schema_after_round_sends_no_typed_tools`: `assert_eq!(w["additionalModelRequestFields"], json!({"tool_choice": {"type": "none"}}))` and `assert_eq!(w["synthesizing"], json!(false))`. Keep the tool-name assert.
  - Do not change `snap_native_json_object_finalizing_turn_anchor` or `native_json_object_tool_choice_none_keeps_anchor`. They must pass unchanged.
  - Update the two snapshots:

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
INSTA_UPDATE=always cargo test -p paigasus-helikon-providers-bedrock snap_native_ 2>&1 | tail -5
git diff --stat -- '*.snap'; git status --short | grep 'snap.new' || true
```

Expected diff: exactly the two named `.snap` files. Each has `"synthesizing": false` and a new `"additionalModelRequestFields": {"tool_choice": {"type": "none"}}`. No other `.snap` file changes.

- [ ] **Step 6: Run the crate tests and see them pass.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo test -p paigasus-helikon-providers-bedrock --all-features 2>&1 | grep -E "^test result|FAILED|panicked" | head -20
```

Expected: every `test result: ok`. The stream tests still pass, because the translator did not change.

- [ ] **Step 7: Commit.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo fmt --all
git add docs/superpowers/specs/2026-12-17-sma-847-bedrock-native-anchor-tool-choice-none-design.md \
  docs/superpowers/probes/2026-12-17-sma-847-bedrock-anchor-probe.rs \
  docs/superpowers/plans/2026-12-17-sma-847-bedrock-native-anchor-tool-choice-none.md \
  crates/paigasus-helikon-providers-bedrock/src/translate/native.rs \
  crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs \
  crates/paigasus-helikon-providers-bedrock/src/translate/typed_tests.rs \
  crates/paigasus-helikon-providers-bedrock/src/fallback.rs \
  crates/paigasus-helikon-providers-bedrock/src/model.rs \
  crates/paigasus-helikon-providers-bedrock/src/translate/snapshots/paigasus_helikon_providers_bedrock__translate__tests__snap_native_json_schema_finalizing_turn_anchor.snap \
  crates/paigasus-helikon-providers-bedrock/src/translate/snapshots/paigasus_helikon_providers_bedrock__translate__tests__snap_native_tool_choice_none_json_schema_finalizing_anchor.snap
git commit -m "fix(providers): SMA-847 send tool_choice none with the bedrock native json schema anchor

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

Stage `model.rs` only if Step 4 changed it.

## Task 2: Response side, the translator rule and the wiring function

**Files:**

- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (struct doc lines 100-134; fields lines 136-183; builders lines 186-225; `ToolUse` start lines 320-380; text delta lines 401-410; `finish_events` lines 836-1020; tests: SMA-865 test lines 4027-4045, property test lines 3533-3580, `forbid_tool_calls_allows_the_synthesized_anchor` lines 2150-2165)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/model.rs` (lines 120-170; tests module from line 234)

**Interfaces:**

- Consumes: `Sent::anchor_tool_choice_none` (Task 1).
- Produces:
  - `impl StreamTranslator { pub(crate) fn anchor_tool_choice_none(mut self, on: bool) -> Self }`.
  - New private fields: `anchor_tool_choice_none: bool`, and `anchor_violation: Option<String>` (the first tool name that the model called under the rule).
  - `#[cfg(test)] #[derive(Debug, PartialEq, Eq)] pub(crate) struct TranslatorRules { pub(crate) synthesizing: bool, pub(crate) anchor_tool_choice_none: bool, pub(crate) forbid_tool_calls: bool, pub(crate) keep_reasoning: bool }`, and `#[cfg(test)] pub(crate) fn rules(&self) -> TranslatorRules`.
  - In `model.rs`: `fn translator_for<T>(sent: Sent<T>, caller_choice: Option<&ToolChoice>, family: ModelFamily) -> (T, StreamTranslator)`.

- [ ] **Step 1: Write the failing stream tests** in `stream.rs` `tests`. Add the helper `fn run_anchor_rule(forbid: bool, events: Vec<ConverseStreamOutput>) -> Vec<Result<ModelEvent, ModelError>>`. It uses `StreamTranslator::new(false).anchor_tool_choice_none(true).forbid_tool_calls(forbid)`, feeds every event, then extends with `t.finish()`.

```rust
fn malformed(name: &str) -> FinishReason {
    FinishReason::MalformedOutput(format!("tool_use of '{name}' under tool_choice none"))
}

#[test]
fn anchor_rule_call_to_the_anchor_is_malformed_output() {
    let out = run_anchor_rule(false, vec![
        message_start(),
        tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME),
        tool_delta(0, "{\"amount\":1234.56,"),
        tool_delta(0, "\"currency\":\"USD\"}"),
        content_block_stop(0),
        message_stop(StopReason::ToolUse),
        metadata(10, 5, None),
    ]);
    assert!(out.iter().all(Result::is_ok), "{out:?}");
    assert!(token_texts(&out).is_empty(), "{out:?}");
    assert!(tool_call_names(&out).is_empty(), "{out:?}");
    assert!(!out.iter().any(|r| matches!(r, Ok(ModelEvent::ToolCallDelta { .. }))));
    assert!(matches!(out[out.len() - 2], Ok(ModelEvent::Usage { .. })), "{out:?}");
    assert_last_finish(&out, malformed(SYNTHESIZED_TOOL_NAME));
}

#[test]
fn anchor_rule_call_to_another_tool_names_that_tool() {
    // tool_use_start(0, "tu_1", "get_balance"), tool_delta(0, "{}"), content_block_stop(0),
    // message_stop(ToolUse), metadata
    // assert: all Ok, no ToolCallDelta, no TokenDelta, last = malformed("get_balance")
}

#[test]
fn anchor_rule_metadata_first_keeps_usage_before_finish() {
    // tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME), tool_delta(0, "{}"), metadata(10, 5, None),
    // message_stop(ToolUse)
    // assert: Usage is second to last, last = malformed(SYNTHESIZED_TOOL_NAME)
}

#[test]
fn anchor_rule_text_then_blank_anchor_is_malformed() {
    // SMA-865 shape: text_delta(0, "{\"a\":1}"), content_block_stop(0),
    // tool_use_start(1, "tu_s", SYNTHESIZED_TOOL_NAME), tool_delta(1, ""), content_block_stop(1),
    // message_stop(EndTurn), metadata
    // assert: token_texts(&out).concat() == "{\"a\":1}", !has_braces(&out),
    //         last = malformed(SYNTHESIZED_TOOL_NAME)
}

#[test]
fn anchor_rule_drops_text_after_the_call() {
    // tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME), content_block_stop(0),
    // text_delta(1, "late"), message_stop(EndTurn), metadata
    // assert: token_texts(&out).is_empty(), last = malformed(SYNTHESIZED_TOOL_NAME)
}

#[test]
fn anchor_rule_text_only_ends_with_stop() {
    // text_delta(0, "{\"amount\":1}"), content_block_stop(0), message_stop(EndTurn), metadata
    // assert: assert_last_finish(&out, FinishReason::Stop), text == "{\"amount\":1}"
}

#[test]
fn anchor_rule_wins_over_forbid_tool_calls() {
    let out = run_anchor_rule(true, /* tool_use_start(0, "tu_1", "get_balance"), tool_delta(0, "{}"),
                                       message_stop(ToolUse), metadata */);
    assert!(out.iter().all(Result::is_ok), "{out:?}");
    assert_last_finish(&out, malformed("get_balance"));
}

#[test]
fn anchor_rule_eof_without_message_stop_gives_no_finish() {
    // tool_use_start(0, "tu_s", SYNTHESIZED_TOOL_NAME), tool_delta(0, "{}") then finish()
    // assert: no Finish, no ToolCallDelta, no TokenDelta
}
```

Extend `every_short_sequence_keeps_the_contract` (line 3533): change `for mode in 0..3` to `0..4`. Add mode `3 => StreamTranslator::new(false).anchor_tool_choice_none(true)`. For mode 3, also assert that `out` has no `ToolCallDelta`, and that every `Err` item is the gate error.

- [ ] **Step 2: Write the failing wiring test** in the `tests` module of `model.rs`.

```rust
fn sent(synthesizing: bool, anchor: bool) -> Sent<()> {
    Sent { output: (), synthesizing, native: anchor, anchor_tool_choice_none: anchor, tool_names: NameRestore::default() }
}

#[test]
fn translator_for_sets_the_rules_of_the_sent_request() {
    let (_, t) = translator_for(sent(false, true), Some(&ToolChoice::None), ModelFamily::Anthropic);
    assert_eq!(t.rules(), TranslatorRules { synthesizing: false, anchor_tool_choice_none: true, forbid_tool_calls: true, keep_reasoning: true });
    let (_, t) = translator_for(sent(true, false), None, ModelFamily::Mistral);
    assert_eq!(t.rules(), TranslatorRules { synthesizing: true, anchor_tool_choice_none: false, forbid_tool_calls: false, keep_reasoning: false });
    let (_, t) = translator_for(sent(false, false), Some(&ToolChoice::Auto), ModelFamily::Anthropic);
    assert!(!t.rules().forbid_tool_calls);
}
```

- [ ] **Step 3: Run the tests and see them fail.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo test -p paigasus-helikon-providers-bedrock anchor_rule 2>&1 | tail -20
```

Expected: a compile error, `no method named 'anchor_tool_choice_none' found for struct 'StreamTranslator'`, and `cannot find function 'translator_for'`.

- [ ] **Step 4: Implement.**
  - Builder `anchor_tool_choice_none(on)`. Doc: the request was the native `JsonSchema` anchor request with `tool_choice: none`. A tool call is then a protocol violation, and the turn ends with `MalformedOutput`.
  - `ToolUse` start: put the check directly after `let mut name = tu.name().to_owned();` and before the `synthesized` test, so it wins over `synthesizing` and over `forbid_tool_calls`. When the rule is on: if `anchor_violation` is `None`, store the name and log `tracing::debug!(target: "paigasus::bedrock::stream", tool = %name, "tool call under tool_choice none on the native anchor request; the turn ends as MalformedOutput")`. Insert no block, so later deltas and the block stop emit nothing. Return `out`.
  - Text delta: when `anchor_violation.is_some()`, emit no `TokenDelta` (log at `debug!` with the same target).
  - `finish_events`: after the `refused_tool_call` check, if `anchor_violation` is `Some(name)`, the terminal is `Ok(Finish { reason: FinishReason::MalformedOutput(format!("tool_use of '{name}' under tool_choice none")) })` for every stop reason. Skip the safety net and the `{}` path. Call `mark_terminal(true)`. `finish()` and `gate_stream_error` need no change.
  - Struct doc: add a section `## Anchor with tool_choice none` that says the above in three sentences.
  - `rules()` and `TranslatorRules` under `#[cfg(test)]`.
  - `model.rs`: before `stream!`, add `let caller_choice = request.model_settings.tool_choice.clone();` and remove the `forbid` local. Replace the destructure and the builder chain (lines 152-170) with `let (output, mut translator) = translator_for(sent, caller_choice.as_ref(), config.family);`. `translator_for` sets `synthesizing`, `native` (until Task 3), `anchor_tool_choice_none`, `forbid_tool_calls(matches!(caller_choice, Some(ToolChoice::None)))`, `keep_reasoning(family == ModelFamily::Anthropic)` and `tool_names`. Give it a `///` doc comment that says it exists for the wiring test.

- [ ] **Step 5: Update the existing stream tests (spec 6.4).**
  - Rename `native_text_then_blank_anchor_gives_no_braces` to `synthesizing_text_then_blank_anchor_gives_no_braces`. Change its translator to `StreamTranslator::new(true)` (the forced path, no `.native`). Keep its asserts. Update its doc comment: the forced path keeps this shape, and the native anchor shape is `anchor_rule_text_then_blank_anchor_is_malformed`. Leave `test_tracing.rs` as it is until Task 3.
  - `forbid_tool_calls_allows_the_synthesized_anchor`: keep the body. Add a doc comment: after SMA-847, `synthesizing` and the caller's `None` are set together only for the `JsonObject` anchor.

- [ ] **Step 6: Run the tests and see them pass.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo test -p paigasus-helikon-providers-bedrock anchor_rule 2>&1 | grep -E "^test |test result"
cargo test -p paigasus-helikon-providers-bedrock --lib -- every_short_sequence_keeps_the_contract translator_for 2>&1 | grep -E "test result"
cargo test -p paigasus-helikon-providers-bedrock --all-features 2>&1 | grep -E "^test result|FAILED|panicked" | head -20
```

Expected: all pass.

- [ ] **Step 7: Commit.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo fmt --all
git add crates/paigasus-helikon-providers-bedrock/src/stream.rs crates/paigasus-helikon-providers-bedrock/src/model.rs
git commit -m "fix(providers): SMA-847 end a bedrock anchor tool call as malformed output

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

## Task 3: Remove the native warning and the `native` field

**Files:**

- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (field lines 141-142; builder lines 197-203; `warn!` lines 340-346; tests lines 1991-2069; `typed_memory_call_with_structured_native_request_finishes_with_tool_calls` line 2821)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/fallback.rs` (`Sent::native` lines 39-40; lines 69, 78, 103, 109)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/model.rs` (`translator_for` and the `sent` test helper)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/test_tracing.rs` (module doc lines 31-35)

**Interfaces:**

- Consumes: Task 2 state.
- Produces: `StreamTranslator` has no `native` field or builder. `Sent` has no `native` field. The `synthesized` branch of the `ToolUse` start has no `warn!`.

- [ ] **Step 1: Port the SMA-904 race test first** (it must pass before and after the removal). Replace `drive_anchor`, `run_anchor_captured` and the three anchor tests (lines 1991-2069) with:

```rust
/// Run a tool block with no block stop and a `tool_use` stop. This reaches
/// the safety-net `warn!` in `finish_events`. It does no capture.
fn drive_safety_net() -> Vec<String> {
    let mut t = StreamTranslator::new(false);
    let mut out = Vec::new();
    for ev in [tool_use_start(0, "tu_1", "get_balance"), message_stop(StopReason::ToolUse), metadata(10, 5, None)] {
        out.extend(t.consume(ev));
    }
    tool_call_names(&out)
}

/// SMA-904: another thread reaches the safety-net `warn!` first. ...
#[test]
fn safety_net_warn_is_captured_after_another_thread_registers_it() {
    test_tracing::start();
    let other = std::thread::spawn(drive_safety_net).join().unwrap();
    assert_eq!(other, vec!["get_balance".to_owned()]);
    let names = drive_safety_net();
    let events = test_tracing::captured();
    assert_eq!(names, vec!["get_balance".to_owned()]);
    assert_eq!(events.len(), 1, "captured: {events:?}");
    assert_eq!(events[0].0, "paigasus::bedrock::stream", "captured: {events:?}");
    assert!(events[0].1.contains("unclosed tool block"), "captured: {events:?}");
}
```

Delete `native_anchor_call_warns_once_and_still_emits_text` and `forced_anchor_call_does_not_warn`. Check `tool_call_names` (line 2591) for its return type and adjust the helper to match.

- [ ] **Step 2: Run the ported test.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo test -p paigasus-helikon-providers-bedrock --lib -- --exact stream::tests::safety_net_warn_is_captured_after_another_thread_registers_it 2>&1 | tail -5
```

Expected: PASS. Then run it 20 times in a loop with the full `stream::tests` set to check for flakes: `for i in $(seq 20); do cargo test -p paigasus-helikon-providers-bedrock --lib stream::tests -q 2>&1 | grep -E "test result" ; done`. Expected: 20 lines with `ok`.

- [ ] **Step 3: Remove the code.**
  - `stream.rs`: delete the `native` field, the `native()` builder and the `if self.native && ... { tracing::warn!(..) }` block. Remove `.native(true)` from `typed_memory_call_with_structured_native_request_finishes_with_tool_calls` and update its doc comment ("on a native structured request" stays true: the request is native, the translator needs no flag).
  - `fallback.rs`: delete `Sent::native` and the `native` locals.
  - `model.rs`: delete `.native(..)` from `translator_for` and `native:` from the test helper `sent`.
  - `test_tracing.rs` lines 31-35: the sibling is now a safety-net test with no capture (for example `net_names_unclosed_block_on_finish`). It reaches the same safety-net `warn!` as `safety_net_warn_is_captured_after_another_thread_registers_it`. Keep the CI run 47665282683 history sentence, and say that it happened with the anchor `warn!` that SMA-847 removed.
  - Search: `git grep -n "\.native(\|anchor \`warn\|structured-output anchor on the native" -- crates/paigasus-helikon-providers-bedrock` must give no result.

- [ ] **Step 4: Run the crate tests.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo test -p paigasus-helikon-providers-bedrock --all-features 2>&1 | grep -E "^test result|FAILED|panicked" | head -20
cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings 2>&1 | tail -3
```

Expected: all pass. Clippy gives no `dead_code` warning.

- [ ] **Step 5: Commit.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo fmt --all
git add crates/paigasus-helikon-providers-bedrock/src/stream.rs crates/paigasus-helikon-providers-bedrock/src/fallback.rs \
  crates/paigasus-helikon-providers-bedrock/src/model.rs crates/paigasus-helikon-providers-bedrock/src/test_tracing.rs
git commit -m "refactor(providers): SMA-847 remove the unreachable bedrock native anchor warning

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

## Task 4: Live tests (code by the implementer, runs by the controller)

**Files:**

- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs` (module doc lines 1-83; imports lines 85-92; `collect_json_max` lines 424-452; `structured_output_finalizing_turn_after_tool_round` lines 742-777)

**Interfaces:**

- Consumes: the public builder `BedrockModel::converse(id).sdk_config(..).extended_thinking(..).build()`, `aws_config` (a normal dependency of the crate), `ExtendedThinking`.
- Produces (test-local):
  - `fn thinking_from_env() -> ExtendedThinking`: `BEDROCK_THINKING` unset gives `Disabled`, `enabled` gives `Enabled { budget_tokens: 1024 }`, `adaptive` gives `Adaptive`. Any other value panics with the value.
  - `async fn live_model(model_id: &str) -> BedrockModel`: `aws_config::defaults(aws_config::BehaviorVersion::v2026_12_14()).load().await`, then the builder with `thinking_from_env()`.
  - `async fn collect_balance(model_id: &str, messages: Vec<Item>) -> serde_json::Value`: the `Balance` schema from the current test, `max_output_tokens` 512 (4096 when thinking is on). It asserts no stream `Err`. It asserts that the last `Finish` reason is `FinishReason::Stop`, with the message `"an anchor call ends as MalformedOutput: {reason:?}"`. It parses the text as JSON.
  - `fn assert_balance(v: &serde_json::Value)`: `(v["amount"].as_f64().unwrap() - 1234.56).abs() < 1e-9` and `v["currency"] == "USD"`.

- [ ] **Step 1: Write the tests.**
  - `structured_output_finalizing_turn_after_tool_round`: keep the skip for a non-Anthropic id. Use `collect_balance` and `assert_balance`. Doc comment: on the native path the request sends `tool_choice: none`. An anchor call ends as `MalformedOutput`, and the test reports that as a failure.
  - New `structured_output_repair_turn_after_tool_round` (`#[tokio::test] #[ignore]`), shape R. Messages: `user("What is my balance?")`, `tool_call("tu_1", "get_balance")`, `tool_result("tu_1", "1234.56 USD")`, `assistant("Your balance is 1234.56 USD.")`, `user(REPAIR)`. `REPAIR` is the exact probe text: `Your previous response did not match the required `Balance` schema. Errors: "amount" is a required property. Reply with ONLY a JSON value matching the schema — no prose, no code fences.` Skip unless the request takes the native path: `uses_native_path_without_thinking(&id) || (is_anthropic(&id) && thinking_from_env() != ExtendedThinking::Disabled)`. Then `assert_balance`.
  - Module doc: add a section `## Anchor with tool_choice none (SMA-847)` with the `BEDROCK_THINKING` variable, a row in the variable table, and the run command from Step 3.

- [ ] **Step 2: Check that the tests compile and skip.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo test -p paigasus-helikon-providers-bedrock --test live -- --ignored structured_output_ 2>&1 | tail -5
```

Expected: with no `BEDROCK_MODEL_ID`, each test prints the skip line and passes.

- [ ] **Step 3 (controller only, not a subagent): Run the live matrix.** This needs AWS. Record each result in the PR body.

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"
export AWS_REGION=eu-central-1 AWS_DEFAULT_REGION=eu-central-1
run() { for i in 1 2 3 4 5; do BEDROCK_MODEL_ID="$1" BEDROCK_THINKING="$2" \
  cargo test -p paigasus-helikon-providers-bedrock --test live -- --ignored --nocapture \
  structured_output_finalizing_turn_after_tool_round structured_output_repair_turn_after_tool_round \
  2>&1 | grep -E "^test |test result"; done; }
run eu.anthropic.claude-sonnet-5-5 ""
run eu.anthropic.claude-opus-5-5 ""
run eu.anthropic.claude-sonnet-5-5 adaptive
run eu.anthropic.claude-haiku-4-5-20251001-v1:0 enabled
```

An empty `BEDROCK_THINKING` must count as unset: make `thinking_from_env` treat `""` like unset. The probe used the `eu.` profiles. If a profile id fails with a `ValidationException` about the model id, list the profiles with `aws bedrock list-inference-profiles --region eu-central-1` and use the matching id. Expected: every run passes. A failure with `MalformedOutput` is the accepted risk of spec section 8: record it with the model and the count. Do not hide it.

- [ ] **Step 4: Commit.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo fmt --all
git add crates/paigasus-helikon-providers-bedrock/tests/live.rs
git commit -m "test(providers): SMA-847 check exact values and the repair shape in the bedrock anchor live tests

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

## Task 5: README and mdBook

**Files:**

- Modify: `crates/paigasus-helikon-providers-bedrock/README.md` (line 116; line 176)
- Modify: `docs/book/src/concepts/model-providers.md` (lines 285-287)

- [ ] **Step 1: Edit the text.**
  - README line 116 and book lines 285-287, same meaning: "On a finalizing turn after a tool round, the provider adds a hidden anchor tool, because Bedrock needs a tool configuration for that history. For `JsonSchema`, the request also sends `tool_choice: none` in `additionalModelRequestFields`, so the model must not call the anchor. If the model calls a tool in spite of this, the turn ends with `FinishReason::MalformedOutput`, and the stream gives no text from that call. An agent loop then sends one repair turn. For `JsonObject`, the anchor has no tool choice, and its text is not constrained."
  - README line 176: change "the provider keeps the hidden anchor tool" to "the provider keeps the hidden anchor tool. For `JsonSchema` it also sends `tool_choice: none` (see above)".

- [ ] **Step 2: Lint.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
npx markdownlint-cli2 crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md 2>&1 | tail -5
mdbook build docs/book 2>&1 | tail -5
```

Expected: `Linting: 2 file(s)` and `Summary: 0 error(s)`. `mdbook build` ends with no error (link check is `error` level).

- [ ] **Step 3: Commit.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
git add crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md
git commit -m "docs(providers): SMA-847 describe tool_choice none on the bedrock native anchor

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

## Task 6: Final verification

- [ ] **Step 1: Run every gate that this change touches.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-bedrock --all-features
cargo test -p paigasus-helikon-workspace-lints
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-bedrock --no-deps --all-features
npx markdownlint-cli2
mdbook build docs/book
git status --short
```

Expected: each command exits 0. The bare `npx markdownlint-cli2` prints `Linting: N file(s)` with N > 0 and `0 error(s)`. `git status --short` shows no change and no `*.snap.new` file.

- [ ] **Step 2: Check spec coverage by grep.**

```bash
cd /Users/smaschek/dev/paigasus/helikon-sma-847 || exit 1
git grep -n "under tool_choice none" -- crates/paigasus-helikon-providers-bedrock/src
git grep -n "\.native(" -- crates/paigasus-helikon-providers-bedrock/src
```

Expected: the first gives the format string in `stream.rs` and the tests. The second gives no result.

- [ ] **Step 3 (controller):** Confirm that the live results of Task 4 Step 3 are in the PR body. Add the SMA-956 note to that issue (spec 4.2): its implementation must re-run the VN probe on the real finalizing-turn shape.
