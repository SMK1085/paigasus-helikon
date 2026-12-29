# SMA-981 OpenAI Reasoning Effort Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A caller can set the reasoning effort of an `OpenAiModel`, `gpt-6-luna` and `gpt-6-sol` can call tools on Chat Completions, and the capability table knows the current models.

**Architecture:** A new builder option holds the effort on the model. Both `build_request` functions send it. `mask_for_backend` reads it to decide if a `gpt-6*` model reports `tools` on chat.

**Tech Stack:** Rust, async-openai 0.43, wiremock.

**Spec:** `docs/superpowers/specs/2026-12-29-sma-981-openai-reasoning-effort-design.md`

## Global Constraints

- Work only in `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-981`. Do not run `git checkout`, `git switch`, `git reset` or `git stash`.
- Rust changes only in `crates/paigasus-helikon-providers-openai`. Do not edit the core crate, the CLI crate, fixtures or CHANGELOGs. Do not bump a version.
- If the caller sets no effort, the request body does not change.
- In `src`, write the vendor paths as `async_openai::types::…`, `async_openai::config::…` or `async_openai::traits::…` only, also in comments. Do not expose an `async_openai` type in the public API.
- `///` docs of public items must not link to private items.
- Text in docs, comments and commits: short sentences, active voice, simple words, no idiom.
- Book prose must not put a digit or number word before "backends".
- Run each cargo command in the foreground and wait for it.
- Before each commit that changes Rust: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-openai --all-features --all-targets -- -D warnings`.
- Commit subject: `<type>(<scope>): SMA-981 <lowercase text>`. Add files by explicit path. End each message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Do not read `.env` files.

## Review Focus

1. A caller uses `chat("gpt-6-luna")` with no effort. `tools` must stay `false`, because OpenAI refuses the call. Task 2.
2. A caller sets `None` on `chat("gpt-6.1-terra")`. Terra accepts `none`, but `tools` must stay `false`. Task 2.
3. A stored reasoning item is refused, so the adapter sends a second request. It must have the same effort. Task 1.
4. A caller sets an effort and `temperature`. The adapter must send both, not drop one. Task 1.
5. A caller gives `with_capabilities` and an effort. The given capabilities must win. Task 2.

---

### Task 1: The effort option and the requests

**Files:** `src/builder.rs`, `src/model.rs`, `src/lib.rs`, `src/backend/chat.rs`, `src/backend/responses.rs`, `tests/responses_replay_wire.rs` (all in the openai crate)

**Interfaces:**

- Produces: `#[derive(Debug, Clone, Copy, PartialEq, Eq)] #[non_exhaustive] pub enum ReasoningEffort { None, Minimal, Low, Medium, High, XHigh, Max }` in `builder.rs`, exported from `lib.rs`.
- Produces: `OpenAiModelBuilder::reasoning_effort(mut self, effort: ReasoningEffort) -> Self`, the builder field `reasoning_effort: Option<ReasoningEffort>`, and the same `pub(crate)` field on `OpenAiModel`.
- Produces: `ReasoningEffort::to_wire(self) -> <async-openai ReasoningEffort>`, `pub(crate)`, with an exhaustive `match`. Not a `From` impl. The vendor type is in `async_openai::types::shared`, or re-exported by the chat and responses modules.

- [ ] **Step 1: Write the failing tests**

In `chat.rs`, next to `store_reaches_the_chat_body`, with its helper `limit_body`:

```rust
#[test]
fn reasoning_effort_reaches_the_chat_body() {
    use crate::ReasoningEffort as E;
    let body = limit_body(OpenAiModel::chat("gpt-6-luna"));
    assert!(body.get("reasoning_effort").is_none(), "{body}");
    for (effort, wire) in [
        (E::None, "none"), (E::Minimal, "minimal"), (E::Low, "low"), (E::Medium, "medium"),
        (E::High, "high"), (E::XHigh, "xhigh"), (E::Max, "max"),
    ] {
        let body = limit_body(OpenAiModel::chat("gpt-6-luna").reasoning_effort(effort));
        assert_eq!(body["reasoning_effort"], wire);
        assert!(body.get("reasoning").is_none(), "{body}");
    }
}
```

In `responses.rs`, next to `store_reaches_the_responses_body`, with its helper `store_body`: `reasoning_effort_reaches_the_responses_body`. It has the same table and asserts `body["reasoning"] == json!({"effort": wire})`, and that `reasoning_effort` is absent. With no effort, `reasoning` is absent.

In each of the two modules, `an_effort_keeps_the_temperature`: a request with `temperature = Some(0.5)` and `top_p = Some(0.5)` on a model with `E::High` has the effort, `temperature` and `top_p` in the body.

In `builder.rs`, next to `model_debug_has_the_store_value`: `model_debug_has_the_reasoning_effort` asserts that the output contains `reasoning_effort: Some(High)`.

In `tests/responses_replay_wire.rs`: `the_second_request_has_the_same_effort`. It builds the model of `model()` with `.reasoning_effort(ReasoningEffort::High)`, serves `refused()`, sends `history(true)`, calls `assert_second_lacks_reasoning`, and asserts `bodies[1]["reasoning"] == json!({"effort": "high"})`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features effort`
Expected: a compile error, because `ReasoningEffort` does not exist.

- [ ] **Step 3: Implement**

Follow the `store` field through the builder, `OpenAiModel::new`, `copy_for_stream` and the hand-written `Debug`. In the Responses body, set only `effort` in the `reasoning` object.

The rustdoc of `reasoning_effort` must say:

- The default sends no effort, and the model uses its own default.
- Each model supports only some levels. OpenAI refuses the others with HTTP 400.
- With a level other than `None`, OpenAI refuses `temperature` and `top_p` on GPT-6 models. The adapter sends them if the caller sets them.
- On the Responses API, a refused effort can cause a second request with no reasoning items, if the history has a reasoning item without encrypted content.

- [ ] **Step 4: Run the crate tests**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

`feat(providers-openai): SMA-981 add a reasoning effort option to the builder`

---

### Task 2: The capabilities

**Files:** `src/capabilities.rs`, `src/builder.rs`

**Interfaces:**

- Consumes: `crate::builder::ReasoningEffort` and the builder field `reasoning_effort` from Task 1.
- Produces: `mask_for_backend(caps, backend: Backend, model_id: &str, effort: Option<ReasoningEffort>) -> ModelCapabilities`.

- [ ] **Step 1: Write the failing tests**

- Add the new ids to `FULL_IDS`: `gpt-5.6`, `gpt-5.6-sol`, `gpt-5.6-terra`, `gpt-5.6-luna`, `gpt-6-sol`, `gpt-6-astra`, `gpt-6.1-sol`, `gpt-6.2-astra`. `current_models_have_full_rows` then checks the flags, with `parallel_tool_calls` and `audio` off.
- Change the existing calls of `mask_for_backend` to pass `None`. Do not change their assertions. In `mask_clears_tools_for_gpt6_on_chat`, use every id of `FULL_IDS` that starts with `gpt-6`.
- Add:

```rust
#[test]
fn effort_none_keeps_tools_for_luna_and_sol_on_chat() {
    use ReasoningEffort as E;
    for id in FULL_IDS.into_iter().filter(|id| id.starts_with("gpt-6")) {
        let tools = |effort| mask_for_backend(lookup(id), Backend::Chat, id, effort).tools;
        assert!(!tools(None), "{id}");
        assert!(!tools(Some(E::Low)), "{id}");
        assert_eq!(tools(Some(E::None)), matches!(id, "gpt-6-luna" | "gpt-6-sol"), "{id}");
        let chat = mask_for_backend(lookup(id), Backend::Chat, id, Some(E::None));
        assert!(!chat.reasoning && !chat.server_managed_state && !chat.parallel_tool_calls, "{id}");
        let responses = mask_for_backend(lookup(id), Backend::Responses, id, Some(E::None));
        assert_eq!(responses, lookup(id), "{id}");
    }
    let dated = "gpt-6-luna-2026-01-01";
    assert!(!mask_for_backend(lookup(dated), Backend::Chat, dated, Some(E::None)).tools);
}
```

- In `builder.rs`: `effort_none_gives_gpt6_luna_tools_on_chat` builds the model through the public builder and asserts `capabilities().tools`. `with_capabilities_wins_over_the_effort` sets `ModelCapabilities::empty()` and `ReasoningEffort::None`, and asserts `!tools`. Use an explicit `api_key`. Do not change `chat_backend_masks_reasoning_for_gpt6_luna`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-openai --lib capabilities`
Expected: a compile error, because `mask_for_backend` has three parameters.

- [ ] **Step 3: Implement**

Add the rows with the flags of the `gpt-6-luna` row. Match the two ids exactly, not by prefix. Update the rustdoc of `mask_for_backend` and the comment above the GPT rows. Add to the rustdoc of `reasoning_effort`: on Chat Completions, `gpt-6-luna` and `gpt-6-sol` accept tools only with `None`, and only then `capabilities()` reports `tools`. The match is on the exact id, so for another id of these models use `with_capabilities`.

- [ ] **Step 4: Run the crate tests**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features`
Expected: PASS.

- [ ] **Step 5: Commit**

`feat(providers-openai): SMA-981 report tools for luna and sol on chat and add current models`

---

### Task 3: The live tests

**Files:** `tests/live.rs`

**Interfaces:** Consumes `ReasoningEffort` and `OpenAiModelBuilder::reasoning_effort` from Task 1, and `BalanceTool` from `live.rs`.

- [ ] **Step 1: Write the test `chat_tool_loop_with_reasoning_effort`**

It is `#[ignore]` and returns early with no key, as the other tests do. For each case it runs an `LlmAgent` with `BalanceTool`, no output type and the prompt "What is my checking account balance?". A case is ok if there is no `RunFailed`, there is one or more `ToolOutputItem`, and the last assistant text contains `1234.56` after `,` is removed.

| Model on chat | Effort | A failure fails the test |
|---|---|---|
| `gpt-6-luna` | `None` | yes |
| `gpt-6-sol` | `None` | yes |
| `gpt-5.6-terra` | `None` | yes |
| `gpt-5.6-terra` | not set | no, it only prints |

For each case it prints `[live] SMA-981 <model> effort=<effort>: <ok or the problem>`. All cases run before the assertion. A start error of `run` is a problem of that case, not a panic.

- [ ] **Step 2: Check that it compiles and does not run by default**

Run: `cargo test -p paigasus-helikon-providers-openai --all-features --test live`
Expected: PASS, with the new test in the `ignored` count.

- [ ] **Step 3: Commit**

`test(providers-openai): SMA-981 add live chat tool loops with a reasoning effort`

---

### Task 4: The documentation

**Files:** `crates/paigasus-helikon-providers-openai/README.md`, `crates/paigasus-helikon-providers-openai/src/lib.rs`, `docs/book/src/concepts/model-providers.md`, `docs/book/src/getting-started/quickstart.md`

- [ ] **Step 1: README and book page**

In both, replace the bullet "With this adapter, GPT-6 models need the Responses API for tool calls." with: "GPT-6 models need the Responses API for tool calls. The exceptions are `gpt-6-luna` and `gpt-6-sol`: they accept tools on Chat Completions with the reasoning effort `none`. See [Reasoning effort](#reasoning-effort)."

Add a section "Reasoning effort" before "Stored responses and reasoning", at the same heading level. It has this example (with the import path of each document, and the fence style that the other examples of the file use):

```rust
let model = OpenAiModel::chat("gpt-6-luna")
    .reasoning_effort(ReasoningEffort::None)
    .build()?;
```

It states these facts:

- The levels, and the field on each API (`reasoning_effort`, `reasoning.effort`). The default sends no field.
- A model accepts only some levels. OpenAI refuses the others with HTTP 400.
- An agent with effort `none` runs without reasoning. For reasoning with tools, use the Responses API.
- GPT-6 models refuse `temperature` and `top_p` with a level other than `none`. The adapter does not remove them.
- The effort is for the model instance, not for one request. For two efforts, build two models.
- `capabilities().tools` matches the exact ids. For another id, use `with_capabilities`. The adapter sends the tools also if the flag is off.
- For `max_output_tokens` on chat, these models need `OutputLimitField::MaxCompletionTokens`.

In the paragraph about the second request, add that a refused effort can also cause it.

- [ ] **Step 2: Crate docs and quickstart**

`lib.rs` gets a short section "Reasoning effort" that links to `OpenAiModelBuilder::reasoning_effort`. In the quickstart, add after "selects Chat Completions instead": "GPT-6 models have limits for tools there. See [Reasoning effort](../concepts/model-providers.md#reasoning-effort)."

- [ ] **Step 3: Check**

```bash
npx --no-install markdownlint-cli2 crates/paigasus-helikon-providers-openai/README.md docs/book/src/concepts/model-providers.md docs/book/src/getting-started/quickstart.md
bash scripts/check-book-sync.sh
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-providers-openai --all-features --no-deps
```

Expected: exit code 0 for each. Check that the anchor `#reasoning-effort` is unique in `model-providers.md`. If it is not, change the heading and each link.

- [ ] **Step 4: Commit**

`docs(providers-openai): SMA-981 document the reasoning effort and tools on chat`

---

### Task 5: The full gates and the live results

- [ ] **Step 1:** Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings` and `cargo test --workspace --all-features`. Expected: PASS.
- [ ] **Step 2 (Sven):** Run `cargo test -p paigasus-helikon-providers-openai --all-features --test live chat_tool_loop -- --ignored --nocapture` with `OPENAI_API_KEY` set. Keep the `[live]` lines for the PR.
- [ ] **Step 3:** Apply spec section 5.5. If Sol fails, remove it from the exception, the tests and the docs. If Terra fails with no effort and passes with `None`, the `gpt-5.6*` ids get the rule of Luna and Sol, with tests and docs. Then make the last live case agree with the result.
