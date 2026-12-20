# SMA-967 resume after an assistant message: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A run with no new input on a history that ends with an assistant message (or holds only `System` items) sends a first request that ends with a user message "Continue.".

**Architecture:** One public core function, `seed_conversation`, builds `history ++ input` and adds the non-stored "Continue." message when the rule of spec 5.1 applies. `TokioRunner` and `TemporalRunner` call it in `load_and_record` in place of their own concatenation. The recorder keeps the original input, so the session never stores the message. The state machine does not change.

**Tech Stack:** Rust workspace, `paigasus-helikon-core`, `paigasus-helikon-runtime-tokio`, `paigasus-helikon-runtime-temporal`, Bedrock and Anthropic providers for live tests.

**Spec:** `docs/superpowers/specs/2026-12-20-sma-967-resume-after-assistant-message-design.md`

## Global Constraints

- The added message is exactly `Item::UserMessage { content: vec![ContentPart::Text { text: "Continue.".into() }] }`.
- The function name must not contain "resume". Use `seed_conversation`.
- The session must never store the added message. No `AgentEvent` shows it.
- No hand-bump of any crate version. Add notes only under `## [Unreleased]`; never edit a released CHANGELOG section.
- Every `tracing` macro needs a `target:` (workspace lint). Core target: `"paigasus::core::runner"`.
- Every new `pub` item has a `///` doc. A `pub` doc must not link to a private item.
- Commit prefix `<type>(<scope>): SMA-967 <message>`; scopes used here: `core`, `runtime-tokio`, `runtime-temporal`, `docs`, `providers` (`providers-bedrock` is not an allowed scope).
- Never `git add -A`. Add explicit paths. Do not run `git checkout`, `git switch`, `git reset`, `git stash` or `git rebase`.
- Work in the foreground. Do not end a task while a cargo command still runs.
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings` for each touched crate.

## Review Focus

1. A history whose last turn item is an `AssistantMessage` with only a `Reasoning` or `ProviderData` part must still get "Continue." (Task 1 test `reasoning_only_assistant_gets_continue`).
2. New input with only a blank user message (`""` or `"  "`) after an assistant history must get "Continue." after the blank message, because the Anthropic translator drops the blank message (Task 1 test `blank_user_input_counts_as_no_input`).
3. A second `resume` must not add two messages, and the session log must grow only by assistant messages (Task 2 test `second_resume_adds_one_message_and_stores_none`).
4. A deferred-call resume (`resuming == true`) must stay untouched; its history ends with tool calls (Task 2 test `deferred_resume_adds_no_continue`).
5. A caller prefill through a runner (new input ends with an assistant message) must reach the model unchanged (Task 1 `prefill_input_is_unchanged` and Task 2 `run_with_prefill_input_is_unchanged`).

---

### Task 1: `seed_conversation` in core

**Files:**
- Modify: `crates/paigasus-helikon-core/src/runner.rs` (new function after `effective_interrupt`, near line 804; new `#[cfg(test)] mod seed_tests`; docs of `Runner::run` lines 70-75, `Runner::resume` lines 154-163, `Runner::resume_streamed` lines 174-179)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` (`## [Unreleased]`)

**Interfaces:**
- Produces: `pub fn seed_conversation(history: Vec<Item>, input: Vec<Item>) -> Vec<Item>`, exported from the crate root through the existing `pub use runner::*;`.

Rule (spec 5.1): return `history ++ input`, then push the "Continue." user message when all hold:
1. `input` has no turn item. A turn item is any item except `Item::System` and except a `UserMessage` whose parts are all `ContentPart::Text` with blank (`trim().is_empty()`) text.
2. The combined list is not empty.
3. The last turn item of the combined list is an `Item::AssistantMessage`, or the combined list has no turn item.
When it pushes, log `tracing::debug!(target: "paigasus::core::runner", "added a continue message: the history ends with an assistant message or holds no turn")`.

- [ ] **Step 1: Write the failing tests in `mod seed_tests`**

Helpers `user(t)`, `asst(t)`, `sys(t)` build items with one text part; `cont()` is the "Continue." user message.

```rust
#[test] fn empty_gives_empty() { assert!(seed_conversation(vec![], vec![]).is_empty()); }
#[test] fn history_ending_with_user_is_unchanged() {
    assert_eq!(seed_conversation(vec![user("q")], vec![]), vec![user("q")]);
}
#[test] fn history_ending_with_tool_call_or_result_is_unchanged() {
    // [user, ToolCall c1] and [user, ToolCall c1, ToolResult c1]: output == input
}
#[test] fn assistant_history_gets_continue() {
    assert_eq!(seed_conversation(vec![user("q"), asst("a")], vec![]),
               vec![user("q"), asst("a"), cont()]);
}
#[test] fn trailing_system_items_are_skipped() {
    // [sys("i"), user("q"), asst("a"), sys("x")] -> same list + cont() at the end
}
#[test] fn summary_only_history_gets_continue() {
    assert_eq!(seed_conversation(vec![sys("summary")], vec![]), vec![sys("summary"), cont()]);
}
#[test] fn reasoning_only_assistant_gets_continue() {
    // last item: Item::AssistantMessage with only a ContentPart::Reasoning part -> cont() pushed
}
#[test] fn user_input_gets_no_continue() {
    assert_eq!(seed_conversation(vec![user("q"), asst("a")], vec![user("n")]),
               vec![user("q"), asst("a"), user("n")]);
}
#[test] fn prefill_input_is_unchanged() {
    assert_eq!(seed_conversation(vec![user("q")], vec![asst("pre")]), vec![user("q"), asst("pre")]);
}
#[test] fn system_only_input_counts_as_no_input() {
    // history [user q, asst a], input [sys s] -> [user q, asst a, sys s, cont()]
}
#[test] fn blank_user_input_counts_as_no_input() {
    // history [user q, asst a], input [user "  "] -> [user q, asst a, user "  ", cont()]
}
```

- [ ] **Step 2: Run the tests, expect a compile failure**

Run: `cargo test -p paigasus-helikon-core --lib seed_tests`
Expected: FAIL, `cannot find function seed_conversation`.

- [ ] **Step 3: Implement `seed_conversation` in `runner.rs`**

The `///` doc says: what the rule is, that the session does not store the message, and "A runner must build its seed conversation with this function, and must not build `history ++ input` itself." Keep the text in a private `const CONTINUE_TEXT: &str = "Continue.";`.

- [ ] **Step 4: Run the tests, expect a pass**

Run: `cargo test -p paigasus-helikon-core --lib seed_tests`
Expected: 11 passed.

- [ ] **Step 5: Update the trait docs in `runner.rs`**

- `Runner::run` (lines 70-75): the runner seeds the conversation with `seed_conversation(history, input.messages)`; describe the added message in one sentence.
- `Runner::resume` and `Runner::resume_streamed`: when the history ends with an assistant message or holds only `System` items, the first request ends with the user message "Continue.". The session does not store it. Link `[`seed_conversation`]`.
Run: `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-core --no-deps` → no warning.

- [ ] **Step 6: Add upgrade notes to `crates/paigasus-helikon-core/CHANGELOG.md` under `## [Unreleased]`**

`### Upgrade notes` bullets (STE, short sentences), covering spec 5.3: new `seed_conversation`; custom runners must use it; `resume` now works after a failed finalizing call and after compaction; the text "Continue."; output type with tools makes a normal turn then finalizing; output type without tools ends its finalizing request with "Continue."; tools can run again; input guardrails see "Continue."; unknown-tool count starts again after an assistant message, continues after a tool result; reasoning blocks of the stored answer are now sent on Anthropic and Bedrock; prompt-cache marker; a host that writes a prefill to the session must send it as new input; the session log does not show the added messages.

- [ ] **Step 7: Format, lint, commit**

```bash
cargo fmt --all && cargo clippy -p paigasus-helikon-core --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-core/src/runner.rs crates/paigasus-helikon-core/CHANGELOG.md
git commit -m "fix(core): SMA-967 add a continue message when a run has no new input"
```

---

### Task 2: `TokioRunner` uses `seed_conversation`

**Files:**
- Modify: `crates/paigasus-helikon-runtime-tokio/src/lib.rs:124-174` (`load_and_record` doc and the non-deferral branch)
- Modify: `crates/paigasus-helikon-runtime-tokio/tests/session_persistence.rs:244-306` (`resume_continues_from_history_without_new_turn`)
- Create: `crates/paigasus-helikon-runtime-tokio/tests/resume_continue.rs`
- Modify: `crates/paigasus-helikon-runtime-tokio/CHANGELOG.md` (`## [Unreleased]`)
- Check: `crates/paigasus-helikon-runtime-tokio/README.md` for a `resume` description; update it if one exists.

**Interfaces:**
- Consumes: `paigasus_helikon_core::seed_conversation(history: Vec<Item>, input: Vec<Item>) -> Vec<Item>` (Task 1).

The test file copies the `RecordingModel`, `say` and `content_text` helpers of `session_persistence.rs` (they are file-local there) and uses `common::{run_context_with_session, text_agent}`. Add a `call(id, name)` script helper (a `ToolCallDelta` + `Finish { reason: ToolCalls }`). An agent with an output type: `LlmAgent::builder::<()>().name("test").shared_model(model).tool(<a no-op tool named "known">).output_type::<String>().build()`. `cont()` is the "Continue." user message. A "failing" model call is an empty script queue (returns `ModelError::Other`); push a script before the resume.

- [ ] **Step 1: Write the failing tests in `tests/resume_continue.rs`**

- `resume_after_failed_finalizing_call_ends_with_continue`: script `[say("The balance is 5.")]`; `run("balance?")` fails; push `say("ok")`, `say("\"5\"")`; `resume` → `Ok`. Assert request 2 (first of the resume) == `[user "balance?", asst "The balance is 5.", cont()]`; request 3 ends with the finalizing message (text starts with `Give your final answer as a JSON value`); no `SessionEvent::UserMessage` with text "Continue." in `session.events(None)`.
- `resume_streamed_after_failed_finalizing_call_ends_with_continue`: the same through `resume_streamed` and `collect()`.
- `output_type_without_tools_finalizes_with_continue`: agent with output type and no tools; seed the session with `[user_message "q", assistant_message "a"]` via `session.append`; script `say("\"x\"")`; `resume` → `Ok`; the only request ends with `cont()`.
- `second_resume_adds_one_message_and_stores_none`: `text_agent`; `run("hello")` with `say("first")`; `resume` with `say("second")`; `resume` with `say("third")`. The third request == `[user hello, asst first, asst second, cont()]` (exactly one "Continue."); the log has 1 user and 3 assistant events.
- `run_with_prefill_input_is_unchanged`: `run` with `AgentInput { messages: [user "q", asst "pre"] }` on an empty session; the request ends with `asst "pre"`.
- `deferred_resume_adds_no_continue`: reuse the deferred setup of `tests/deferred.rs` (`resume_approved_runs_the_tool_once_with_recorded_args`); assert that no request holds a "Continue." user message.
- `compacted_history_ends_with_continue`: `CompactingSession::builder(MemorySession::new(), summary_model).threshold(1).build()`, where `summary_model` returns `say("summary")`; `run("hello")` with `say("first")` (compaction runs on append); then `resume` with `say("second")`. The resume request has no non-System item before the last item, and its last item is `cont()`.
- `on_run_start_injection_comes_after_continue`: a `Hook` that returns `HookDecision::InjectSystemMessage { text: "note" }` on `HookEvent::OnRunStart`; seed `[user q, asst a]`; `resume`. The request ends with `[asst a, cont(), System "note"]`.
- `sequential_children_get_continue`: `SequentialAgent::new("seq", "d").then(text_agent A).then(text_agent B)` with separate recording models; seed `[user q, asst a]`; `resume`. The first request of each child ends with `cont()`.
- `unknown_count_continues_after_tool_result`: agent with tool "known"; seed `[user q, ToolCalled c1 "nope", ToolReturned c1 "unknown tool: nope", ToolCalled c2 "nope", ToolReturned c2 "unknown tool: nope"]`; script `call("c3","nope")`; `resume` → `Err`, with `AgentError::UnknownToolCallsRepeated { turns: 3, .. }`.
- `unknown_count_restarts_after_assistant_message`: the same seed plus `assistant_message "text"`; scripts `call("c3","nope")`, `say("done")`; `resume` → `Ok`.

- [ ] **Step 2: Run the tests, expect failures**

Run: `cargo test -p paigasus-helikon-runtime-tokio --test resume_continue`
Expected: the "Continue." tests FAIL (no added message); `run_with_prefill_input_is_unchanged`, `deferred_resume_adds_no_continue` and `unknown_count_continues_after_tool_result` pass already.

- [ ] **Step 3: Use `seed_conversation` in `load_and_record`**

In the non-deferral branch: `recorder.record_input(&input.messages);` stays before the merge; then `agent_input.messages = seed_conversation(snapshot.messages, input.messages);`. Update the doc comment ("Other runs get `history ++ input.messages`, as before.") to name `seed_conversation`.

- [ ] **Step 4: Change `resume_continues_from_history_without_new_turn`**

The resume request now holds 2 user messages: "hello" and "Continue.". The persisted log stays `[User, Asst first, Asst second]`. Rename the assertion text accordingly.

- [ ] **Step 5: Run the crate tests, expect a pass**

Run: `cargo test -p paigasus-helikon-runtime-tokio`
Expected: all pass.

- [ ] **Step 6: Upgrade note in `crates/paigasus-helikon-runtime-tokio/CHANGELOG.md` under `## [Unreleased]`**

One `### Upgrade notes` block: a run with no new input now adds the non-stored "Continue." message when the history ends with an assistant message or holds only `System` items; this also applies to `runtime-axum`, `runtime-actix` and the HTTP and WebSocket endpoints of `runtime-agentcore`, but not to AG-UI. Point to the core notes for the effects.

- [ ] **Step 7: Format, lint, commit**

```bash
cargo fmt --all && cargo clippy -p paigasus-helikon-runtime-tokio --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-runtime-tokio/src/lib.rs crates/paigasus-helikon-runtime-tokio/tests/session_persistence.rs crates/paigasus-helikon-runtime-tokio/tests/resume_continue.rs crates/paigasus-helikon-runtime-tokio/CHANGELOG.md
git commit -m "fix(runtime-tokio): SMA-967 continue a resumed run after an assistant message"
```

---

### Task 3: `TemporalRunner` uses `seed_conversation`

**Files:**
- Modify: `crates/paigasus-helikon-runtime-temporal/src/runner.rs:22-30` (module docs), `:367-389` (`load_and_record`), tests in `mod tests` (line 439)
- Modify: `crates/paigasus-helikon-runtime-temporal/CHANGELOG.md` (`## [Unreleased]`)
- Check: `crates/paigasus-helikon-runtime-temporal/README.md` for a `resume` description.

**Interfaces:**
- Consumes: `seed_conversation` (Task 1).

- [ ] **Step 1: Write the failing unit tests in `mod tests`**

- `load_and_record_adds_continue_for_no_input`: a `MemorySession` with `[user_message "q", assistant_message "a"]`; `load_and_record(&session, "a", AgentInput::new())`; the merged messages end with the "Continue." user message; `recorder.lock().unwrap().drain()` holds no `SessionEvent::UserMessage`.
- `load_and_record_adds_nothing_for_new_input`: the same session, `AgentInput::from_user_text("n")`; the merged messages end with user "n" and hold no "Continue.".

- [ ] **Step 2: Run, expect the first test to fail**

Run: `cargo test -p paigasus-helikon-runtime-temporal --lib load_and_record_`
Expected: `load_and_record_adds_continue_for_no_input` FAILS.

- [ ] **Step 3: Use `seed_conversation` in `load_and_record`**

`recorder.record_input(&input.messages)` stays first; `merged.messages = seed_conversation(snapshot.messages, input.messages);`. Update the module docs (lines 22-30) and the function doc. Do not change `driver.rs` or `workflow.rs`.

- [ ] **Step 4: Run the crate tests, expect a pass**

Run: `cargo test -p paigasus-helikon-runtime-temporal`
Expected: all pass (the live tests stay ignored).

- [ ] **Step 5: Upgrade note under `## [Unreleased]`**

The same behavior as Task 2. Add: the message is in `WorkflowInput::conversation`, the workflow start input, so a run in progress does not change on replay.

- [ ] **Step 6: Format, lint, commit**

```bash
cargo fmt --all && cargo clippy -p paigasus-helikon-runtime-temporal --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-runtime-temporal/src/runner.rs crates/paigasus-helikon-runtime-temporal/CHANGELOG.md
git commit -m "fix(runtime-temporal): SMA-967 continue a resumed run after an assistant message"
```

---

### Task 4: book and Gemini comment

**Files:**
- Modify: `docs/book/src/concepts/agent-loop.md:61` (unknown-tool count paragraph)
- Modify: `docs/book/src/concepts/sessions.md` (the runner section near line 423, "Before the run")
- Modify: `crates/paigasus-helikon-providers-gemini/src/translate/request.rs:393-399` (doc of `TRAILING_MODEL_TURN_PROMPT`)

- [ ] **Step 1: Edit `agent-loop.md:61`**

Replace the last sentence ("A text answer in the history does not reset the count ...") with: a run with no new input continues the count when the history ends with a tool result. When the history ends with an assistant message, the runner adds the user message "Continue.", so the count starts again.

- [ ] **Step 2: Edit `sessions.md`**

After "Before the run, it calls `session.snapshot()` ...": the runner builds the seed with `seed_conversation`. With no new input, a history that ends with an assistant message or holds only `System` items gets the user message "Continue.". The session does not store it.

- [ ] **Step 3: Edit the Gemini doc comment**

The translator still adds "Continue." for a caller history that ends with a model turn. Remove "for example a resumed run"; say that `TokioRunner` and `TemporalRunner` already add a user message for a resumed run.

- [ ] **Step 4: Verify**

Run: `npx markdownlint-cli2 docs/book/src/concepts/agent-loop.md docs/book/src/concepts/sessions.md` → `0 error(s)` and "Linting: 2 file(s)".
Run: `bash scripts/check-book-sync.sh` → exit 0.
Run: `mdbook build docs/book` if `mdbook` is installed → no error; else note "not run".
Run: `cargo test -p paigasus-helikon-providers-gemini --lib` → pass.

- [ ] **Step 5: Commit**

```bash
git add docs/book/src/concepts/agent-loop.md docs/book/src/concepts/sessions.md crates/paigasus-helikon-providers-gemini/src/translate/request.rs
git commit -m "docs(docs): SMA-967 describe the continue message of a resumed run"
```
(`docs` is an allowed scope.)

---

### Task 5: live tests through `TokioRunner`

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/Cargo.toml` (`[dev-dependencies]`: `paigasus-helikon-runtime-tokio = { path = "../paigasus-helikon-runtime-tokio" }`, path-only, no version)
- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs` (new section in the module docs + tests)
- Modify: `crates/paigasus-helikon-providers-anthropic/Cargo.toml` and `tests/live.rs` (the same)

**Interfaces:**
- Consumes: `TokioRunner`, `MemorySession`, `SessionEvent::{user_message, assistant_message}`, the existing `BalanceTool`, `AccountBalance`, `live_model` (Bedrock) and `thinking_from_env` helpers of each `live.rs`.

Each test: seed a `MemorySession` with `user_message "What is my checking account balance?"` and `assistant_message "Your checking account balance is 1234.56 USD."` (agent "balance"); build the same agent as `run_balance_agent` (Bedrock) or `agent_with_output_type_finalizes` (Anthropic); `TokioRunner.resume(&agent, ctx_with(session), RunConfig::default())`; assert `Ok`, no `RepairStarted`, and the final text parses as `AccountBalance` with amount 1234.56 and currency "USD". Print `[live] SMA-967 <model>: ok` or the error.

- [ ] **Step 1: Add the dev-dependencies and the tests**

- Bedrock: `resume_after_assistant_answer_with_output_type` (uses `BEDROCK_MODEL_ID`) and `resume_after_assistant_answer_without_output_type` (no output type; assert `Ok` and a non-empty final text).
- Anthropic: `resume_after_assistant_answer_with_output_type`, skip with the existing `skip_if_no_key()`, model `claude-sonnet-5-5`.
- Module docs: a "Resume after an assistant answer (SMA-967)" section with the run command.

- [ ] **Step 2: Compile**

Run: `cargo test -p paigasus-helikon-providers-bedrock -p paigasus-helikon-providers-anthropic --test live --no-run` → builds.
Run: `cargo build -p paigasus-helikon-providers-bedrock` (lib only) → builds, so the dev-dep does not leak.

- [ ] **Step 3: Run live on Bedrock**

In a subshell: `eval "$(aws configure export-credentials --profile maip-dev-admin --format env)"; unset AWS_PROFILE`, then for each of `eu.anthropic.claude-sonnet-5-5`, `eu.anthropic.claude-opus-5-5`, `mistral.devstral-2-123b`, `eu.anthropic.claude-haiku-4-5-20251001-v1:0`, `eu.amazon.nova-lite-v1:0` (confirm exact ids from the SMA-956 runs in `tests/live.rs` docs or `aws bedrock list-inference-profiles`):
`AWS_DEFAULT_REGION=eu-central-1 BEDROCK_MODEL_ID=<id> cargo test -p paigasus-helikon-providers-bedrock --test live resume_after_assistant_answer_with_output_type -- --ignored --nocapture`
Also: Sonnet 5.5 with `BEDROCK_THINKING=adaptive`, and `resume_after_assistant_answer_without_output_type` on Sonnet 5.5. Never print the exported values.
Expected: each prints `ok`. Record the table for the PR body.

- [ ] **Step 4: Control run on `main` behavior (proof of the fix)**

Temporarily revert only the `seed_conversation` call in `runtime-tokio/src/lib.rs` (edit, do not use git), run the Sonnet 5.5 Bedrock test, expect the prefill rejection, then restore the call and run again. Record both results.

- [ ] **Step 5: Anthropic API**

Run with `ANTHROPIC_API_KEY` if it is set; otherwise record "not tested live (no key)".

- [ ] **Step 6: Lint and commit**

```bash
cargo fmt --all && cargo clippy -p paigasus-helikon-providers-bedrock -p paigasus-helikon-providers-anthropic --all-features --all-targets -- -D warnings
git add crates/paigasus-helikon-providers-bedrock/Cargo.toml crates/paigasus-helikon-providers-bedrock/tests/live.rs crates/paigasus-helikon-providers-anthropic/Cargo.toml crates/paigasus-helikon-providers-anthropic/tests/live.rs Cargo.lock
git commit -m "test(providers): SMA-967 add live resume tests"
```

---

### Final check (after all tasks)

Run the CLAUDE.md gates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`, `bash scripts/check-book-sync.sh`, `bash scripts/check-breaking-cascade.sh` (expect pass, no version change).
