# SMA-956 Finalizing User Message Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The finalizing turn after a text answer ends with a user message, so models that reject an assistant prefill accept it.

**Architecture:** `transition()` in core builds the finalizing message, adds it to the request and returns it in `conversation_appends`. Both drivers already apply `conversation_appends`. No provider changes its behavior.

**Tech Stack:** Rust workspace, `cargo test`, mdBook.

**Spec:** `docs/superpowers/specs/2026-12-19-sma-956-finalizing-turn-user-message-design.md`

## Global Constraints

- Message text, exact (`{name}` is `OutputType::name`): ``Give your final answer as a JSON value that matches the `{name}` schema. Reply with ONLY the JSON value — no prose, no code fences.``
- Only the `CallingModel` arm for a response with no tool call changes, and only when `ctx.output` is `Some`. The append is unconditional there.
- The `Start` to `Finalizing` arm, the repair arm and all provider behavior do not change.
- No public API change. No version bump in any `Cargo.toml`.
- Docs, comments and the changelog use Simplified Technical English: short sentences, active voice.
- Do not write `SMA-` ids in new public `///` docs. In tests, `SMA-956` is fine.
- Work in the worktree root. Do not run `git checkout`, `switch`, `reset`, `stash`, `merge` or `push`. Run cargo in the foreground.
- Commit prefix `<type>(<scope>): SMA-956 ...`, with the trailer `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. The model gives an empty answer after a tool result: the request ends with the finalizing message (Task 1).
2. The finalizing output is invalid: the repair request has no two assistant messages in sequence, and the finalizing message occurs one time (Task 1).
3. An `OnTurnStart` hook injects a system message on the finalizing turn: the last conversation turn is still the finalizing message (Task 1).
4. The answer has reasoning blocks: the translators send them in order on the finalizing turn (Task 2).
5. Gemini gets the new shape: no second user turn "Continue." (Task 2).

---

### Task 1: Core transition, drivers and documentation

**Files:**
- Modify: `crates/paigasus-helikon-core/src/loop_state.rs` (finalizing arm near line 499, `conversation_appends` doc near line 243, new helper beside `repair_message`)
- Modify: `crates/paigasus-helikon-core/tests/common/mod.rs` (`MockModel` records requests)
- Modify: `crates/paigasus-helikon-core/CHANGELOG.md` (`[Unreleased]`)
- Modify: `docs/book/src/concepts/agent-loop.md`, `docs/book/src/concepts/structured-output-builder.md`
- Test: `crates/paigasus-helikon-core/tests/transition_unit.rs`, `tests/structured_output.rs`, `crates/paigasus-helikon-runtime-temporal/src/driver.rs`

**Interfaces:**
- Produces: private `fn finalizing_message(name: &str) -> Item` (a `UserMessage` with one `Text` part); test helper `MockModel::requests(&self) -> Vec<ModelRequest>`.

- [ ] **Step 1: Write the failing transition tests** in `transition_unit.rs`. Use `OutputType::from_schema::<Answer>()` and `const FINALIZING: &str` with the exact text for the name `Answer`. `Item` implements `PartialEq`? If not, compare with `format!("{:?}")`.

  - `finalizing_request_after_text_answer_ends_with_user_message`: conversation `[user "q", call c1, result c1, assistant "It is 1."]`, one tool def, state `CallingModel { turn: 1 }`, input `ModelResponse` with the assistant item. Assert `request.messages == conversation + [user FINALIZING]` and `conversation_appends == [user FINALIZING]`.
  - `finalizing_request_after_empty_answer_ends_with_user_message`: conversation `[user "q", call c1, result c1]`, input `ModelResponse` with `items: vec![]`. Same two assertions.
  - `start_to_finalizing_appends_nothing`: no tools, `Start` input, conversation `[user "q"]`. Assert `request.messages == conversation` and `conversation_appends.is_empty()`.
  - `text_answer_without_output_type_appends_nothing`: `output: None`. Assert `LoopState::Done(_)` and `conversation_appends.is_empty()`.

- [ ] **Step 2: Write the failing full-run tests** in `structured_output.rs`. First make `MockModel` store each `ModelRequest` and add `requests()`.

  - `repair_request_keeps_the_finalizing_message_once`: an agent with a tool and an output type; scripts: text "Looks fine.", then `not json`, then valid JSON. Assert that the last four messages of `requests()[2]` are, in order: assistant "Looks fine.", the finalizing message, assistant "not json", a user message that starts with "Your previous response did not match". Assert that the finalizing message occurs one time in that request.
  - `injected_system_message_comes_after_the_finalizing_message`: a hook that returns `HookDecision::InjectSystemMessage { text: "INJECTED" }` on `OnTurnStart` (see `tests/injection.rs`). Assert for `requests()[1]` that the last item is the `System` item and that the last item that is not `System` is the finalizing message.

- [ ] **Step 3: Write the failing Temporal test** `finalizing_request_after_text_turn_ends_with_user_message` in `driver.rs`: a plan with the `search` tool def and `OutputType::from_schema::<Answer>()`; render instructions, first `CallModel`, `apply_model(model_text_turn("It is 1."))`, next effect. Assert that the last message is a `UserMessage` whose text contains ``matches the `Answer` schema`` and that the message before it is the assistant answer. Then `apply_model(model_text_turn("not json"))` and assert that the finalizing message occurs one time in the repair request.

- [ ] **Step 4: Run and see the failures**

  Run: `cargo test -p paigasus-helikon-core --test transition_unit --test structured_output; cargo test -p paigasus-helikon-runtime-temporal --lib driver`
  Expected: the tests that expect the new message fail on the message assertions. The two "appends nothing" tests pass.

- [ ] **Step 5: Implement** `finalizing_message` and use it in the arm. Update the arm comment: the request ends with a user message because some models reject a request that ends with an assistant message. Change the `conversation_appends` doc example to "a finalizing or repair message".

- [ ] **Step 6: Run the same command.** Expected: PASS. Then `cargo test -p paigasus-helikon-core --all-features` and `cargo test -p paigasus-helikon-runtime-temporal --lib`. Expected: PASS. If `trybuild_ui` fails only on compiler message text, report it and do not re-bless.

- [ ] **Step 7: Documentation.**
  - `agent-loop.md`: in the paragraph about `Finalizing`, say that after a text answer the loop adds a user message to the finalizing request. It asks for the final answer as JSON and gives the schema name. Some models reject a request that ends with an assistant message. The message is not an event and is not stored in the session.
  - `structured-output-builder.md`: one or two sentences with the same fact, beside the description of the finalizing turn. Say that the message gives only the name of the schema, and that the provider sends the schema.
  - Core `CHANGELOG.md`, under `[Unreleased]`, a `### Upgrade notes` list: the new message and its effect on each provider; affected models that now work (Claude Sonnet 4.6, Sonnet 5.5, Opus 5.5, Devstral 2); the model now gets the reasoning blocks of its answer on this turn on Anthropic and Bedrock; a custom driver must apply `conversation_appends`; not replay-breaking on Temporal; `Runner::resume` after a failed finalizing call still ends with an assistant message, so start a run with a new user message instead.

- [ ] **Step 8: Check and commit**

  Run: `cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-core -p paigasus-helikon-runtime-temporal --all-features --all-targets -- -D warnings && bash scripts/check-book-sync.sh && npx markdownlint-cli2 docs/book/src/concepts/agent-loop.md docs/book/src/concepts/structured-output-builder.md`
  Expected: no error. If `npx` has no local package, run `npm ci` first.
  Commit: `fix(core): SMA-956 end the finalizing turn with a user message`

### Task 2: Translator tests for the new shape

**Files:**
- Modify: `crates/paigasus-helikon-providers-gemini/src/translate/request.rs` (doc of `TRAILING_MODEL_TURN_PROMPT`, tests near line 1684)
- Modify (tests only): `crates/paigasus-helikon-providers-anthropic/src/translate/request.rs` (module of `trailing_assistant_message_sends_no_thinking`), `crates/paigasus-helikon-providers-bedrock/src/translate/replay_tests.rs`

**Interfaces:**
- Consumes: only the message text of Global Constraints.

These tests pin behavior that exists. They pass when you write them. For each one, prove that it can fail: break the expectation, see it fail, restore it.

- [ ] **Step 1: Gemini.** Rename `finalizing_shape_ends_with_user_turn_and_keeps_signature` to `caller_history_ending_with_model_turn_keeps_signature`. Add `finalizing_shape_gets_no_continue_turn`: the same items plus `user(<finalizing text>)`. Expected contents: the four contents of the old test, then one user text turn with the finalizing text, and no "Continue." turn. Correct the doc of `TRAILING_MODEL_TURN_PROMPT`: the reason is a caller history that ends with a model turn, for example a resumed run. The core finalizing request ends with a user message.
- [ ] **Step 2: Anthropic.** Add `finalizing_shape_sends_the_thinking_of_the_answer`: `[user "q", call t1, result t1, asst(thinking(0, "r", "SIG_FAKE_1"), text "a", text_pos(1)), user <finalizing text>]`. Assert that the assistant message before the last user message is `[thinking block, text "a"]` in that order, and that the last message is the user text.
- [ ] **Step 3: Bedrock.** Add `finalizing_shape_sends_the_reasoning_of_the_answer` in `replay_tests.rs` with the same shape (`block(0, "S1")`, `text_pos(1, 1)`, text "a"). Assert on `replay(&items)` the full message list: reasoning before text in the answer, and the user text last.
- [ ] **Step 4: Run**

  Run: `cargo test -p paigasus-helikon-providers-gemini -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --lib`
  Expected: PASS.
- [ ] **Step 5: Check and commit**

  Run: `cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-providers-gemini -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --all-targets -- -D warnings`
  Commit: `test(providers): SMA-956 pin the finalizing shape in the translators`

### Task 3: Live tests with thinking and OpenAI

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs` (`run_balance_agent` and its callers)
- Modify: `crates/paigasus-helikon-providers-anthropic/tests/live.rs` (`agent_with_output_type_finalizes`)
- Modify: `crates/paigasus-helikon-providers-openai/tests/live.rs`, and its `Cargo.toml` dev-dependencies only if a crate is missing

**Interfaces:**
- Consumes: nothing from Tasks 1 and 2. The tests are `#[ignore]`. Compile them, but do not run them live: the coordinator runs them.

- [ ] **Step 1: Reasoning report.** In both tests, set `reasoning: bool` to true when the text answer before the finalizing output holds a `ContentPart::ProviderData` or `ContentPart::Reasoning` part. Print `reasoning=true|false` in the existing `[live] SMA-956` line. Do not fail on `false`.
- [ ] **Step 2: A prompt that needs reasoning.** When thinking is on, the "without tool" case uses: `My account opened with 1000.00 USD. Then these bookings came in: +410.10, -87.54, -88.00. Do not call a tool. What is the balance now? Think step by step, then answer in one sentence.` The correct result is 1234.56 USD, so the assertions do not change.
- [ ] **Step 3: Anthropic thinking switch.** Add `thinking_from_env()` that reads `ANTHROPIC_THINKING` with the same rules as `BEDROCK_THINKING` in the Bedrock file. With thinking on, `max_output_tokens` is 4096, and the model list is `claude-sonnet-5-5` and `claude-opus-5-5` for `adaptive`, `claude-haiku-4-5` for `enabled`. Document the variable in the module header.
- [ ] **Step 4: OpenAI.** Add an ignored test `agent_with_output_type_finalizes`: the same `BalanceTool` agent on `OpenAiModel::chat("gpt-4o-mini")` and `OpenAiModel::responses("gpt-4o-mini")`, with the prompts of the Anthropic test. Assert: no `RunFailed`, no `RepairStarted`, at least two `TurnStarted`, output 1234.56 and `USD`. Skip with the existing `key_set()`.
- [ ] **Step 5: Check and commit**

  Run: `cargo test -p paigasus-helikon-providers-bedrock -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-openai --test live` (ignored tests do not run), `cargo fmt --all -- --check`, and clippy with `--all-targets -- -D warnings` for the three crates.
  Expected: no failure, no warning.
  Commit: `test(providers): SMA-956 cover thinking and openai in the live agent tests`

### Task 4: Live runs and full gates (coordinator)

- [ ] **Step 1:** Run the live tests on the models and settings of spec section 6. Bedrock: Sonnet 5.5, Opus 5.5, Haiku 4.5, Devstral 2, Nova Lite 20 times; thinking adaptive and enabled. Anthropic: the four models, plus thinking. Gemini: `live_agent_structured_output_with_tool`. OpenAI: the new test.
  Expected: no prefill error. Nova Lite passes at about the rate of the old code (39 of 40).
- [ ] **Step 2:** Run the CI gates of `CLAUDE.md`: `fmt`, `clippy`, `test`, `doc`, the scripts of the `fmt` job, and `mdbook build docs/book`.
- [ ] **Step 3:** Add the results to the spec as section 8 and commit: `docs(specs): SMA-956 record the live results`.
