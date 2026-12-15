# SMA-946 Stable Bedrock Tool-Round Live Tests Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Three Bedrock live tests that send one round after a tool result get a bounded tool loop, so that a valid extra tool call from the model does not fail them.

**Architecture:** A pure function `classify_turn` decides for one `ModelTurn` if the loop continues, stops, or fails. It has unit tests that run in CI. An async helper `run_tool_loop` sends the rounds, collects each one with `ModelTurnAccumulator`, and uses `classify_turn`. Three live tests use the helper. The README and the mdBook get one sentence on the memory note.

**Tech Stack:** Rust, `paigasus-helikon-core` (`ModelTurnAccumulator`, `ModelTurn`), `paigasus-helikon-providers-bedrock` live tests, mdBook.

**Spec:** `docs/superpowers/specs/2026-12-15-sma-946-bedrock-memory-live-test-design.md` (read section 4.1 and section 9).

## Global Constraints

- Change only `crates/paigasus-helikon-providers-bedrock/tests/live.rs`, `crates/paigasus-helikon-providers-bedrock/README.md` and `docs/book/src/concepts/model-providers.md`. No change in `src/`. No change in any `Cargo.toml`. No version bump.
- All prose (doc comments, README, book) is ASD-STE100 Simplified Technical English: short sentences, active voice, no idiom.
- The maximum number of rounds is 3 for each loop.
- The tool result text for a `memory` call is `OK`.
- The placeholder names are the literals `paigasus_structured_output` and `__paigasus_structured_output__` (`src/translate/tools.rs`, not public).
- The test names do not change.
- Commit format: `<type>(<scope>): SMA-946 <lowercase message>`, scopes from `.versionrc`. Each commit message ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Stage explicit paths only.
- Gates before each commit: `cargo fmt --all -- --check` and `cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings`.

## Review Focus

- A turn with text and a tool call: the loop must keep the text in the history (the `AssistantMessage` from `turn.items`) and continue. It must not stop on the text.
- Parallel tool calls in one turn: each call gets exactly one `ToolResult`, after all the items of the turn.
- A turn with no tool call that ends with `Length`: the loop must fail with the finish reason in the message, not pass on cut-off text.
- A call to the placeholder: the message must name SMA-844 section 5.7, so that a reader does not look for a memory fault.
- The Nova test: a later round that calls `x_tool` (the stripped name) must fail. The allowed list holds only the declared names, so the restore check also covers rounds 2 and 3.

---

### Task 1: `classify_turn` and `run_tool_loop`, used by `live_typed_memory_native_structured_after_round`

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs` (imports at lines 79-83; new helpers after `memory_request`, near line 1057; the test near line 1117; the module doc near line 13)

**Interfaces:**
- Produces (all private to `tests/live.rs`):

```rust
/// What a bounded tool loop does after one turn.
#[derive(Debug, PartialEq)]
enum Step {
    /// Run each call `(call_id, name, args)` and send the next round.
    Continue(Vec<(String, String, serde_json::Value)>),
    /// The final answer: the text of the turn.
    Done(String),
}

/// The text parts of the `AssistantMessage` items of `turn`, joined.
fn turn_text(turn: &ModelTurn) -> String;

/// Check one turn of a bounded tool loop. Panics on a turn that the loop
/// must not accept. `round` counts from 1.
fn classify_turn(
    label: &str,
    round: usize,
    max_rounds: usize,
    allowed: &[&str],
    turn: &ModelTurn,
) -> Step;

/// Send `base`, then one more round for each accepted tool turn, at most
/// `max_rounds` rounds. Returns the final text and the number of rounds.
async fn run_tool_loop(
    label: &str,
    model_id: &str,
    base: ModelRequest,
    allowed: &[&str],
    max_rounds: usize,
    result_for: fn(&str, &serde_json::Value) -> String,
) -> (String, usize);

/// The result text for a `memory` call: always `OK`.
fn memory_result(_name: &str, _args: &serde_json::Value) -> String;
```

`classify_turn` rules, in this order (each panic message starts with `"{label} round {round}: "`):

1. Collect the `Item::ToolCall` items of `turn.items`.
2. If there is at least one call:
   - A call named `paigasus_structured_output` or `__paigasus_structured_output__` panics with a message that contains `calls the structured-output placeholder` and `SMA-844 section 5.7`.
   - A call whose name is not in `allowed` panics with `calls a tool that is not allowed`, and the name.
   - `turn.finish_reason != FinishReason::ToolCalls` panics with `a tool call must end with ToolCalls`, and the reason.
   - `round >= max_rounds` panics with `still holds a tool call after {max_rounds} rounds`.
   - If `turn_text(turn)` is not blank, print `[live] {label} round {round}: text and a tool call: {text:?}`.
   - Return `Step::Continue(calls)`.
3. If there is no call: `turn.finish_reason != FinishReason::Stop` panics with `a turn without a tool call must end with Stop`, and the reason. Otherwise return `Step::Done(turn_text(turn))`.

`run_tool_loop` rules:

- Round `r` clones `base` and sets `messages` to the history. Round 1 uses `base.messages`.
- Load the model once with `BedrockModel::from_env(model_id)`.
- Feed each event to `ModelTurnAccumulator::new("live")`. An `Err` event panics with `"{label} round {r}: stream error: {e:?}"`. An `Err` from `finish()` panics with `"{label} round {r}: turn does not assemble: {e}"`.
- On `Step::Continue(calls)`: append `turn.items` to the history, then one `tool_result(&call_id, &result_for(&name, &args))` for each call, in the order of `calls`.
- On `Step::Done(text)`: print exactly one line, `[live] SMA-946 test={label} rounds={r} calls={calls:?}`. `calls` is a `Vec<Vec<String>>`, one entry for each round. Each name is `name`, or `name:command` when `args["command"]` is a string. Then return `(text, r)`.

- [ ] **Step 1: Write the failing unit tests**

Add these non-ignored `#[test]` functions to `tests/live.rs`. Build turns with `ModelTurn::new(items, TokenUsage::default(), reason)`. Use the existing `assistant(...)` helper for text. Build a call with `Item::ToolCall { call_id, name, args }`.

```rust
#[test]
fn classify_memory_call_continues() {
    // one memory call {"command":"create","path":"/memories/progress.md"}, ToolCalls, round 1 of 3
    // assert_eq!(classify_turn(..), Step::Continue(vec![(id, "memory", args)]))
}
#[test]
fn classify_text_and_call_continues() {
    // assistant("{\"capital\":\"Paris\"}") + one memory call, ToolCalls
    // assert!(matches!(classify_turn(..), Step::Continue(c) if c.len() == 1))
}
#[test]
fn classify_parallel_calls_continue_in_order() {
    // two memory calls "a" then "b", ToolCalls -> Continue with ids ["a", "b"]
}
#[test]
fn classify_text_stop_is_done() {
    // assistant("{\"capital\":\"Paris\"}"), Stop -> Step::Done("{\"capital\":\"Paris\"}".into())
}
#[test]
#[should_panic(expected = "SMA-844 section 5.7")]
fn classify_placeholder_call_panics() { /* name "paigasus_structured_output", allowed ["memory"] */ }
#[test]
#[should_panic(expected = "SMA-844 section 5.7")]
fn classify_legacy_placeholder_call_panics() { /* name "__paigasus_structured_output__" */ }
#[test]
#[should_panic(expected = "calls a tool that is not allowed")]
fn classify_unknown_tool_panics() { /* name "x_tool", allowed ["_x_tool", "get_balance"] */ }
#[test]
#[should_panic(expected = "a tool call must end with ToolCalls")]
fn classify_call_with_stop_panics() { /* memory call, Stop */ }
#[test]
#[should_panic(expected = "a turn without a tool call must end with Stop")]
fn classify_text_with_length_panics() { /* assistant("{\"cap"), Length */ }
#[test]
#[should_panic(expected = "still holds a tool call after 3 rounds")]
fn classify_call_in_last_round_panics() { /* memory call, ToolCalls, round 3 of 3 */ }
#[test]
fn memory_call_name_shows_the_command() {
    // the helper that formats a call for the log line gives "memory:create"
    // for args {"command":"create"} and "get_balance" for args {}
}
```

The last test pins the log format. Name the formatter `fn call_label(name: &str, args: &serde_json::Value) -> String` and use it in `run_tool_loop`.

- [ ] **Step 2: Run the unit tests and verify that they fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --test live classify_ 2>&1 | tail -20`
Expected: compile errors for `classify_turn`, `Step` and `call_label`.

- [ ] **Step 3: Implement `Step`, `turn_text`, `call_label`, `classify_turn`, `memory_result` and `run_tool_loop`**

Add `ModelTurn`, `ModelTurnAccumulator` and `TokenUsage` to the `paigasus_helikon_core` import. Put a comment above the placeholder literals that names `src/translate/tools.rs` (`SYNTHESIZED_TOOL_NAME`, `LEGACY_SYNTHESIZED_TOOL_NAME`) and says that the module is not public. Doc comments use STE.

- [ ] **Step 4: Run the unit tests and verify that they pass**

Run: `cargo test -p paigasus-helikon-providers-bedrock --test live 2>&1 | tail -20`
Expected: all non-ignored tests pass (the new tests and `native_gate_matches_static_list`). The ignored tests are listed as ignored.

- [ ] **Step 5: Use the loop in `live_typed_memory_native_structured_after_round`**

Keep the name, the `#[tokio::test]`, the `#[ignore]`, and the skip guard. Replace the single `collect` call with:

```rust
let mut req = memory_request(memory_round());
req.model_settings.response_format = Some(capital_format());
req.model_settings.max_output_tokens = Some(1024);
let (text, _rounds) = run_tool_loop(
    "live_typed_memory_native_structured_after_round",
    &model_id, req, &["memory"], 3, memory_result,
).await;
// then the same JSON parse and `capital` assertion as today
```

Replace the doc comment of the test with an STE text of 4 to 7 sentences. It says: the model can write a note with the `memory` tool before it answers (SMA-946); the test answers each `memory` call with `OK` and sends the next round, at most 3 rounds; every other turn fails the test; the cap and the rate come from Claude Sonnet 5.5 samples only.

In the module doc (the "Native memory tool (SMA-844)" section near line 44), add one STE sentence: three tests (`live_typed_memory_native_structured_after_round`, `live_typed_memory_two_turns` and `nova_1_underscore_tool_round_trip`) run a loop of at most 3 rounds after a tool result, and print one `[live] SMA-946` line with the round count.

- [ ] **Step 6: Verify the build and the gates**

Run: `cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings && cargo test -p paigasus-helikon-providers-bedrock --test live 2>&1 | tail -5`
Expected: no fmt diff, no clippy warning, `test result: ok`.

- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/tests/live.rs
git commit -m "test(providers): SMA-946 loop the native structured memory live test over extra memory calls

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: Use the loop in `live_typed_memory_two_turns` (turn 2) and `nova_1_underscore_tool_round_trip` (turn 2)

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs` (`live_typed_memory_two_turns` near line 1061; `nova_1_underscore_tool_round_trip` near line 1207)

**Interfaces:**
- Consumes: `run_tool_loop`, `memory_result` from Task 1.
- Produces: `fn nova_result(name: &str, args: &serde_json::Value) -> String`.

Continue rule for each test (from spec section 9, Q1):

| Test | `allowed` | Result for each call | Final turn |
|------|-----------|----------------------|------------|
| `live_typed_memory_two_turns`, turn 2 | `["memory"]` | `memory_result`: `OK` | `Stop`, text not blank |
| `nova_1_underscore_tool_round_trip`, turn 2 | `["_x_tool", "get_balance"]` | `nova_result`: `_x_tool` gives `Record abc-1: balance 42 USD.`; `get_balance` gives `Balance: 42 USD.`; any other name gives `OK` | `Stop`, text not blank |

The Nova test has no memory tool. Its model can call `_x_tool` again or call `get_balance` to answer. Both are valid. A call with the stripped name `x_tool` fails (it is not in `allowed`), so the restore check of turn 1 also covers rounds 2 and 3.

- [ ] **Step 1: Write the failing unit test for `nova_result`**

```rust
#[test]
fn nova_result_answers_each_declared_tool() {
    assert_eq!(nova_result("_x_tool", &serde_json::json!({"_id": "abc-1"})), "Record abc-1: balance 42 USD.");
    assert_eq!(nova_result("get_balance", &serde_json::json!({})), "Balance: 42 USD.");
}
```

- [ ] **Step 2: Run it and verify that it fails**

Run: `cargo test -p paigasus-helikon-providers-bedrock --test live nova_result 2>&1 | tail -5`
Expected: compile error, `nova_result` not found.

- [ ] **Step 3: Implement `nova_result` and change the two tests**

`live_typed_memory_two_turns`: keep turn 1 unchanged. Replace the turn-2 `collect` call with `run_tool_loop("live_typed_memory_two_turns", &model_id, req, &["memory"], 3, memory_result)`, where `req` is `memory_request(memory_round())` with `max_output_tokens = Some(1024)`. Keep the assertion that the text is not blank.

`nova_1_underscore_tool_round_trip`: keep turn 1 and all its assertions unchanged. Replace the turn-2 code (the second request and its stream loop) with `run_tool_loop("nova_1_underscore_tool_round_trip", &model_id, req, &["_x_tool", "get_balance"], 3, nova_result)`. `req` has the same messages, tools, `ToolChoice::Auto` and `max_output_tokens = Some(1024)` as today. Keep the assertion that the text is not blank. `run_tool_loop` already asserts `Stop`. The `model` value of turn 1 stays for turn 1 only.

Add one STE sentence to the doc comment of each test: a later round can call a tool again, so turn 2 is a loop of at most 3 rounds (SMA-946).

- [ ] **Step 4: Verify the build, the gates and the unit tests**

Run: `cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-providers-bedrock --all-features --all-targets -- -D warnings && cargo test -p paigasus-helikon-providers-bedrock --test live 2>&1 | tail -5`
Expected: no diff, no warning, `test result: ok`.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/tests/live.rs
git commit -m "test(providers): SMA-946 loop the two-turn memory and nova round-trip live tests

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 3: Document the memory note in the README and the mdBook

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md` ("Provider tool types" section, after the paragraph that starts "Only `memory_*` types use the typed entry", near line 182)
- Modify: `docs/book/src/concepts/model-providers.md` (the Bedrock paragraph that starts "Bedrock uses provider tool types for Claude models", near line 456)

- [ ] **Step 1: Add the text**

README, a new paragraph after the "Only `memory_*` types" paragraph (exact text):

```markdown
With the typed memory tool and a `JsonSchema` or `JsonObject` response format, Claude Sonnet 5.5 can write a note to its memory directory before it answers. The turn then ends with `FinishReason::ToolCalls` and has no JSON text. This is model behavior. An agent loop runs the call and gets the answer in the next turn. If you call `Model::invoke` directly, handle the tool call and send the next turn.
```

mdBook, append these sentences to the end of the Bedrock paragraph (exact text):

```markdown
With the typed memory tool and a structured response format, Claude Sonnet 5.5 can write a memory note before it answers. The turn then ends with a tool call and no JSON text. The agent loop runs the call and gets the answer in the next turn.
```

- [ ] **Step 2: Verify the book and the Markdown lint**

Run: `mdbook build docs/book 2>&1 | tail -5`
Expected: no error and no linkcheck warning.

Run markdownlint with explicit paths. In a `.claude/worktrees` checkout the default glob lints 0 files, so copy the two files into the lint clone at `/private/tmp/claude-501/s/174051367200/scratchpad/mdlint-clone` at the same relative paths, and run `npx markdownlint-cli2 crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md` there.
Expected: `Linting: 2 file(s)` and `Summary: 0 error(s)`.

- [ ] **Step 3: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/README.md docs/book/src/concepts/model-providers.md
git commit -m "docs(providers): SMA-946 describe the memory note before a structured answer on bedrock

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 4: Live verification (the controller runs it, not a subagent)

No file changes. The controller runs this task because it needs AWS credentials. Credentials come from `eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"` in the same shell as the cargo command. No credential value is printed. Region: `eu-central-1`.

- [ ] **Step 1:** `live_typed_memory_native_structured_after_round` on `eu.anthropic.claude-sonnet-5-5`, 30 runs. Pass: 30 of 30, and at least 5 runs with `rounds>=2` in the `[live] SMA-946` lines. If fewer than 5 runs need round 2, run more until 5 do. One failure stops the work for a new analysis.
- [ ] **Step 2:** the same test on Opus 5.5 (`eu.anthropic.claude-opus-5-5`, else `global.anthropic.claude-opus-5-5`), 10 runs. Pass: 10 of 10. If no Opus 5.5 profile works in `eu-central-1`, record that, and add one STE sentence to the doc comment of the test that it was not measured on Opus 5.5.
- [ ] **Step 3:** the same test once on `eu.anthropic.claude-sonnet-4-6`. Pass: the skip message.
- [ ] **Step 4:** `live_typed_memory_two_turns`, 10 runs on `eu.anthropic.claude-sonnet-5-5` and 5 runs on `eu.anthropic.claude-sonnet-4-6`. Pass: all.
- [ ] **Step 5:** `nova_1_underscore_tool_round_trip`, 10 runs on a Nova 1 model that `eu-central-1` serves (for example `eu.amazon.nova-lite-v1:0`). Pass: all.
- [ ] **Step 6:** Record the counts of runs by rounds for each sample. The PR body states them, and the bounds of spec section 6 (30 of 30 shows a remaining failure rate below about 10%; the pooled round-2 result bounds a second note).
