# SMA-968 Responses assistant text Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `OpenAiModel::responses` accepts a history that holds an assistant text.

**Architecture:** Only the `Item::AssistantMessage` arm of `to_responses_input` changes. It writes the text as a plain string in `content`. New tests go through the `async-openai` parse step, which the old tests skipped.

**Tech Stack:** Rust, `async-openai` 0.43, `serde_json`, `wiremock`, `tokio`.

**Spec:** `docs/superpowers/specs/2026-12-19-sma-968-responses-assistant-text-design.md`

## Global Constraints

- Work only in the worktree `.claude/worktrees/sma-968` on branch `feature/sma-968-openai-responses-backend-rejects-every`. Do not switch branches and do not merge.
- Stage explicit paths only. Never use `git add -A`.
- `build_request` does not change. No public API changes. No version changes.
- Write doc comments, test comments and changelog text in ASD-STE100 Simplified Technical English.
- Example data is personal finance.
- End each commit message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

Each line has a test in Task 1.

- Two text parts in one assistant message: one message, joined with `\n`.
- An assistant message with an empty text and a tool call: no message, the call stays.
- Reasoning between two text parts: the reasoning is dropped, the texts join.
- Text with quotes and newlines: the string arrives unchanged.
- An assistant message with only an empty text between two user messages: the request builds without it.

---

### Task 1: Write the assistant text as a string

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/translate/request.rs` (doc comment and `Item::AssistantMessage` arm of `to_responses_input`; `responses_tests`; `provider_data_dropped_without_warning`)
- Modify: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs` (test module only)
- Modify: `crates/paigasus-helikon-providers-openai/tests/responses_wire.rs`

**Interfaces:**
- Consumes: `fn text_of(parts: &[ContentPart]) -> String`, `fn build_request(&OpenAiModel, &ModelRequest) -> Result<CreateResponse, ModelError>`.
- Produces: the wire shape `{"type": "message", "role": "assistant", "content": "<text>"}`.

- [ ] **Step 1: Add the failing `build_request` tests** next to `build_request_sets_stream_true`. Each test compares `serde_json::to_value(build_request(&model, &req).unwrap()).unwrap()["input"]` with the full expected array.
  - `build_request_accepts_assistant_text_between_user_messages`: user "What is my balance?", assistant "Your balance is 1234.56 USD.", user "And in EUR?". Item 1 is `{"type":"message","role":"assistant","content":"Your balance is 1234.56 USD."}`.
  - `build_request_accepts_assistant_text_with_nested_tool_use`: an assistant message with `Text` "I check the balance." and `ToolUse` `c1`/`get_balance`/`{}`, then `Item::ToolResult` `c1`. Order: message, `function_call`, `function_call_output`.
  - `build_request_accepts_assistant_text_then_tool_call_item`: the same history with a separate `Item::ToolCall`. The `input` is equal to that of the previous test.
  - `build_request_accepts_every_item_form`: system, user text plus image URL, assistant text, call, result, user. The typed image part has an extra `"detail": "auto"`.
  - `build_request_accepts_an_empty_assistant_text`: user, assistant `""`, user. The `input` has only the two user messages.
- [ ] **Step 2: Add the failing wire test** `assistant_text_in_history_reaches_the_wire` in `tests/responses_wire.rs`: send user, assistant text, user through `Model::invoke`. Read the body with `server.received_requests()`. Assert that `input[1]` is `{"type":"message","role":"assistant","content":"Your balance is 1234.56 USD."}` and that each stream item is `Ok`.
- [ ] **Step 3: Run the new tests on the old translator**

Run: `cargo test -p paigasus-helikon-providers-openai assistant_text` and `cargo test -p paigasus-helikon-providers-openai build_request_accepts`
Expected: each new test FAILS with `data did not match any variant of untagged enum InputItem`. Record the output.

- [ ] **Step 4: Change the arm.** Call `text_of(content)`. If the result is not empty, push the message with the string. The `ToolUse` hoist stays as it is. Update the doc comment: system and user messages use a list of parts, and an assistant message uses a string, because `async-openai` accepts an assistant message without `id` and `status` only in that form (SMA-968).
- [ ] **Step 5: Update the translator tests.**
  - Add the test helper `fn responses_input(items: &[Item]) -> Value`. It calls `to_responses_input`, asserts that `serde_json::from_value::<Vec<async_openai::types::responses::InputItem>>` accepts a clone, and returns the value. Use it in place of each `to_responses_input` call in the tests of this file.
  - Rename `assistant_text_emits_output_text_part` to `assistant_text_emits_string_content` and assert the full item.
  - Use the new shape in `tool_result_then_user_message_request_shape`.
  - Add `assistant_text_parts_join_with_newline`: `Text` "a", `Reasoning`, `Text` "say \"b\"\nc" gives `"a\nsay \"b\"\nc"`.
  - Add `empty_assistant_text_keeps_its_tool_calls`: `Text` "" plus `ToolUse` gives only the `function_call` item.
- [ ] **Step 6: Run the checks**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features`, `cargo test -p paigasus-helikon-provider-stream-conformance`, `cargo fmt --all -- --check`, `cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings`
Expected: PASS, no warnings.

- [ ] **Step 7: Commit** the three files: `fix(providers-openai): SMA-968 send assistant text to responses as a string`

### Task 2: Live tests and changelogs

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/tests/live.rs`
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` (`[Unreleased]`, second upgrade note)
- Modify: `crates/paigasus-helikon-providers-openai/CHANGELOG.md` (`[Unreleased]`)

**Interfaces:**
- Consumes: the fix of Task 1; `paigasus_helikon_runtime_tokio::TokioRunner`; `Runner::run(&self, agent, ctx, AgentInput, RunConfig) -> Result<RunResult, RunError>`; `RunResult::final_output: String`; `RunContext::with_session(Arc<dyn Session>)`.

- [ ] **Step 1: Extend `agent_with_output_type_finalizes`.** Loop over `[("openai-chat", OpenAiModel::chat as fn(_) -> _), ("openai-responses", OpenAiModel::responses)]`, or an equal form that compiles. Put the backend label in the `println!` line and in each failure. Remove the doc paragraph that excludes Responses.
- [ ] **Step 2: Add `responses_two_user_turns`** (`#[ignore]`, `key_set()` guard). One `Arc<MemorySession>` goes to two `TokioRunner` runs of the same agent on `OpenAiModel::responses("gpt-4o-mini")`. Turn 1: "My monthly savings target is 250 EUR. Confirm it in one sentence." Turn 2: "What is my monthly savings target?" Assert that `final_output` of turn 1 is not empty and that `final_output` of turn 2 contains `250`.
- [ ] **Step 3: Add `responses_replays_text_with_tool_call`** (`#[ignore]`, `key_set()` guard). Fixed history: user "What is my balance?"; one assistant message with `Text` "I check the balance. The reference number of this request is 48213." and `ToolUse` `call_1`/`get_balance`/`{}`; tool result "1234.56 USD"; user "Which reference number did you give me? Reply with the number only." Give the request the `get_balance` tool and `ToolChoice::None`. Assert that each event is `Ok`, that the joined `TokenDelta` text contains `48213`, and that the last event is `Finish`.
- [ ] **Step 4: Correct the core changelog.** Replace the sentence "The OpenAI Responses backend still fails on this turn, as before, because it rejects a history that holds an assistant text." with "The OpenAI Responses backend needs the `paigasus-helikon-providers-openai` release that contains SMA-968. An older release fails on this turn, because it rejects a history that holds an assistant text."
- [ ] **Step 5: Add to the provider changelog** under `[Unreleased]`:

```markdown
### Upgrade notes

- SMA-968: `OpenAiModel::responses` now accepts a history that holds an assistant text. Before, each such request failed with `data did not match any variant of untagged enum InputItem` and did not reach OpenAI. This stopped the second turn of a session and the finalizing turn of an agent with an output type.
- SMA-968: the Responses backend sends an assistant text as one string. It joins more than one text part with a newline, as the Chat backend does. It sends no message for an empty text.
```

- [ ] **Step 6: Check that the tests compile**

Run: `cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings`, `cargo fmt --all -- --check`
Expected: PASS. Do not report a live pass: without `OPENAI_API_KEY` the tests return early.

- [ ] **Step 7: Commit** the live tests as `test(providers-openai): SMA-968 cover the responses backend in the live agent tests` and the changelogs as `docs(core): SMA-968 correct the responses note in the changelog`.

### Task 3: Live run (needs the key; not for a subagent)

- [ ] **Step 1:** With `OPENAI_API_KEY` set, run `cargo test -p paigasus-helikon-providers-openai --test live -- --ignored --nocapture agent_with_output_type_finalizes responses_two_user_turns responses_replays_text_with_tool_call`.
Expected: 3 passed, with `ok` in each `[live]` line. Record the counts in section 7 of the spec. This is a condition for the merge.
