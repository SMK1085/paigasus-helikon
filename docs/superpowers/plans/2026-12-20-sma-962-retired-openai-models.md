# SMA-962 Retired OpenAI Models Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Move all user-facing OpenAI code off retired models to `OpenAiModel::responses("gpt-6-luna")`, and bring the capability table up to date.

**Architecture:** A data change in the openai crate (`KNOWN_MODELS`, a model-family rule in `mask_for_backend`), a one-line backend switch in the CLI, and text changes in examples, READMEs and the mdBook. No public API changes. Core does not change.

**Tech Stack:** Rust workspace, async-openai, mdBook.

**Spec:** `docs/superpowers/specs/2026-12-20-sma-962-retired-openai-models-design.md`

## Global Constraints

- Do not edit anything under `crates/paigasus-helikon-core/`.
- Do not edit captured fixtures, provenance comments, `docs/superpowers/**` (except this plan) or CHANGELOGs.
- Offline (mock-server) tests keep their model ids, except tests that read the capability table.
- Example and doc model line: `OpenAiModel::responses("gpt-6-luna")`.
- Chat live tests and the LiteLLM fallback: `gpt-5.4-mini`.
- Commit format: `<type>(<scope>): SMA-962 <lowercase subject>`. Allowed scopes include `providers-openai`, `cli`, `facade`, `tools`, `providers`, `docs`.
- Work in `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-962` only. Do not run `git checkout`, `git switch`, `git reset` or `git stash`.
- Run every cargo command in the foreground and wait for it to finish.
- Before each commit that changes Rust: `cargo fmt --all` and `cargo clippy --workspace --all-features --all-targets -- -D warnings`.
- Book prose must not put a digit or number word before "backends" (`scripts/check-book-sync.sh` rule D).

## Review Focus

1. A user who calls `OpenAiModel::chat("gpt-6-luna")` reads `capabilities().tools`. Expected: `false`. Pinned in Task 1 (`mask_clears_tools_for_gpt6_on_chat`).
2. A user who calls `chat("gpt-5.4-mini")` keeps tools on the chat backend. Expected: `tools == true`. Pinned in Task 1.
3. A user who still passes a retired id (`gpt-5`, `o3`) gets the conservative defaults, not an error. Pinned in Task 1 (`retired_ids_fall_back_to_conservative_defaults`).
4. A `with_capabilities` override must still win over the mask change. The existing test `with_capabilities_override_wins_over_table_lookup` covers this. Do not change its assertions.
5. A CLI sidecar with `provider = "openai"` builds a Responses model. Pinned in Task 3 (`openai_def_builds_responses_backend`).

---

### Task 1: Capability table and chat mask

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/src/capabilities.rs`
- Modify: `crates/paigasus-helikon-providers-openai/src/builder.rs:127` (caller) and the two `o3` tests at `:238-261`

**Interfaces:**
- Produces: `pub(crate) fn mask_for_backend(caps: ModelCapabilities, backend: Backend, model_id: &str) -> ModelCapabilities`. Builder call: `mask_for_backend(lookup(&self.model_id), self.backend, &self.model_id)`.

- [ ] **Step 1: Write the failing tests in `capabilities.rs` `mod tests`**

```rust
const FULL_IDS: [&str; 7] = ["gpt-5.4", "gpt-5.4-mini", "gpt-5.5", "gpt-6-luna",
    "gpt-6.1-terra", "gpt-6.2-sol", "gpt-6.3-astra"];

#[test]
fn current_models_have_full_rows() {
    for id in FULL_IDS {
        let c = lookup(id);
        assert!(c.streaming && c.tools && c.structured_output && c.server_managed_state
            && c.reasoning && c.vision && c.prompt_caching, "{id}");
        assert!(!c.audio, "{id}");
        let parallel = matches!(id, "gpt-5.4-mini" | "gpt-5.5");
        assert_eq!(c.parallel_tool_calls, parallel, "{id}");
    }
}

#[test]
fn retired_ids_fall_back_to_conservative_defaults() {
    for id in ["gpt-5", "o1", "o1-mini", "o3", "o3-mini", "gpt-3.5-turbo"] {
        assert!(KNOWN_MODELS.iter().all(|(k, _)| *k != id), "{id} still in table");
        assert_eq!(lookup(id), conservative_defaults(), "{id}");
    }
}

#[test]
fn mask_clears_tools_for_gpt6_on_chat() {
    for id in ["gpt-6-luna", "gpt-6.1-terra", "gpt-6.2-sol", "gpt-6.3-astra"] {
        let c = mask_for_backend(lookup(id), Backend::Chat, id);
        assert!(!c.tools && !c.parallel_tool_calls && !c.reasoning && !c.server_managed_state, "{id}");
        assert!(c.streaming && c.structured_output, "{id}");
        assert!(mask_for_backend(lookup(id), Backend::Responses, id).tools, "{id}");
    }
    let c = mask_for_backend(lookup("gpt-5.4-mini"), Backend::Chat, "gpt-5.4-mini");
    assert!(c.tools && c.parallel_tool_calls);
}
```

If `ModelCapabilities` has no `PartialEq`, compare field by field. Update the two existing mask tests to pass a model id (`"gpt-4o"`). Update `cache_eligible_models_advertise_prompt_caching`: its list becomes the four `gpt-4o`/`gpt-4.1` ids plus `FULL_IDS`. Delete the `gpt-3.5-turbo` assertion and fix the comment.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai --lib capabilities` — Expected: compile error or FAIL.

- [ ] **Step 3: Implement**

- Remove rows `gpt-3.5-turbo`, `o1`, `o1-mini`, `o3`, `o3-mini`, `gpt-5`.
- Add the seven `FULL_IDS` rows with the flags the test pins.
- In `mask_for_backend`, `Backend::Chat` additionally clears `tools` and `parallel_tool_calls` when `model_id.starts_with("gpt-6")`. Document the rule in the doc comment: GPT-6 tool calls need the Responses API, or `reasoning_effort: none`, which the chat backend does not send.
- Update the module comment about which family is which. The comment says "Responses-family reasoning models"; keep it accurate.

- [ ] **Step 4: Update the builder.** Change the caller at `builder.rs:127`. Rename `responses_backend_preserves_reasoning_and_server_state_for_o3` → `..._for_gpt6_luna` and `chat_backend_masks_reasoning_for_o3` → `..._for_gpt6_luna`, with id `"gpt-6-luna"`. The chat test also asserts `!model.capabilities().tools`.

- [ ] **Step 5: Run** `cargo test -p paigasus-helikon-providers-openai` — Expected: all pass.

- [ ] **Step 6: Commit** `fix(providers-openai): SMA-962 add current models to the capability table and drop retired ones`. Body: lookups of `gpt-5`, `o1`, `o1-mini`, `o3`, `o3-mini` and `gpt-3.5-turbo` now give the conservative defaults; GPT-6 models on the chat backend do not report tools.

### Task 2: Live tests

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/tests/live.rs` (the uncommitted change in the worktree already moves the Responses tests to `gpt-6-luna` and gives `agent_with_output_type_finalizes` a per-backend model id; keep it)

- [ ] **Step 1:** Change every `OpenAiModel::chat("gpt-4o-mini")` and the chat entry of the `backends` array to `"gpt-5.4-mini"`. `grep -n gpt-4o live.rs` gives no hit.
- [ ] **Step 2:** Change the module doc cost line (`~$0.001`) to say that one run costs a few cents, because the models use reasoning tokens.
- [ ] **Step 3: Run** `cargo test -p paigasus-helikon-providers-openai --test live --no-run` — Expected: compiles.
- [ ] **Step 4: Commit** `test(providers-openai): SMA-962 run the live tests on current models`.
- [ ] **Step 5 (Sven, at the end):** the live run in the Verification task.

### Task 3: CLI switch to the Responses backend

**Files:**
- Modify: `crates/paigasus-helikon-cli/src/model.rs:28` (doc), `:82-86` (`chat` → `responses`)
- Modify: `crates/paigasus-helikon-cli/src/sidecar.rs:69` (doc example id → `gpt-6-luna`)
- Modify: `crates/paigasus-helikon-cli/tests/sidecar.rs:18,67` (`gpt-6-luna`)
- Create: `crates/paigasus-helikon-cli/tests/openai_backend.rs` (its own test binary, so setting `OPENAI_API_KEY` cannot race another test)
- Modify: `crates/paigasus-helikon-cli/README.md:33`, `docs/book/src/reference/cli.md:88,106`

- [ ] **Step 1: Write the failing test**

```rust
//! Pins the backend the CLI builds for `provider = "openai"` (SMA-962).
//! Own binary: it sets OPENAI_API_KEY for the whole process.

#[test]
fn openai_def_builds_responses_backend() {
    // SAFETY: single-test binary; no other thread reads the environment.
    unsafe { std::env::set_var("OPENAI_API_KEY", "sk-test") };
    let def = ModelDef::Openai { id: "gpt-6-luna".to_owned() };
    let model = build_model(&def, std::path::Path::new(".")).unwrap();
    // server_managed_state survives only on the Responses backend.
    assert!(model.capabilities().server_managed_state);
    assert!(model.capabilities().tools);
}
```

Use `set_var` with or without `unsafe` as the crate's edition requires.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-cli --test openai_backend` — Expected: FAIL on `server_managed_state` (needs Task 1).
- [ ] **Step 3: Implement.** `OpenAiModel::responses(id)` in `build_model`. The `CliModel::OpenAi` doc becomes "An OpenAI model (Responses API)". Update the tests at the top of `tests/model.rs` only if its module doc becomes false.
- [ ] **Step 4: Docs.** CLI README and `reference/cli.md` use `gpt-6-luna`. Add one sentence to each: the CLI uses the OpenAI Responses API; a server set with `OPENAI_BASE_URL` must serve `/responses`.
- [ ] **Step 5: Run** `cargo test -p paigasus-helikon-cli` — Expected: all pass.
- [ ] **Step 6: Commit** `fix(cli): SMA-962 build openai models on the responses api`. Body: the CLI now calls `/responses`; a server set with `OPENAI_BASE_URL` that serves only Chat Completions no longer works.

### Task 4: Examples and the facade README

**Files:**
- Modify: `crates/paigasus-helikon/examples/{budget_assistant_openai,graph_report,multi_agent_triage,streaming_console,swarm_finance}.rs`
- Modify: `crates/paigasus-helikon-tools/examples/{explore_sandbox,web_research}.rs`
- Modify: `crates/paigasus-helikon/README.md:58`

- [ ] **Step 1:** Replace each `OpenAiModel::chat("gpt-5-mini")` and `OpenAiModel::chat("gpt-5")` with `OpenAiModel::responses("gpt-6-luna")`. Update the `//!` notes that name the model id (`budget_assistant_openai.rs:14`, `streaming_console.rs:9`). Do not change the README code fence type.
- [ ] **Step 2: Run** `cargo build -p paigasus-helikon --all-features --examples && cargo build -p paigasus-helikon-tools --all-features --examples && cargo test -p paigasus-helikon --all-features --doc` — Expected: success.
- [ ] **Step 3: Commit** two commits: `fix(facade): SMA-962 use gpt-6-luna on the responses api in the examples` and `fix(tools): SMA-962 use gpt-6-luna on the responses api in the examples`.

### Task 5: The openai and LiteLLM docs, and the book

**Files:**
- Modify: `crates/paigasus-helikon-providers-openai/README.md:19` and `src/lib.rs:16`
- Modify: `crates/paigasus-helikon-providers-litellm/README.md:25`, `src/lib.rs:32` (`fallbacks(["gpt-5.4-mini"])`)
- Modify: `docs/book/src/introduction.md`, `getting-started/quickstart.md`, `concepts/agent-loop.md`, `concepts/multi-agent-patterns.md`, `concepts/model-providers.md` (lines 30, 126, 660)

- [ ] **Step 1:** Model lines become `OpenAiModel::responses("gpt-6-luna")`. `model-providers.md:30` comment example becomes `"gpt-6-luna"`. The quickstart explanation line 153 names `responses` and says that `OpenAiModel::chat(id)` selects Chat Completions. In `model-providers.md` line ~129, describe `OpenAiModel::responses(id)` and `chat(id)`.
- [ ] **Step 2:** Add the three-fact note to the OpenAI section of `model-providers.md` and to the openai README:
  - GPT-6 models need the Responses API for tool calls.
  - Use `chat(id)` with `base_url` for OpenAI-compatible servers, which often serve only Chat Completions.
  - The Responses API stores responses by default (`store: true`), and the adapter does not change that.
- [ ] **Step 3: Run**
  - `cargo test -p paigasus-helikon-providers-openai --doc && cargo test -p paigasus-helikon-providers-litellm --doc`
  - `mdbook build docs/book`, which must give no linkcheck error
  - `bash scripts/check-book-sync.sh`, which must pass
  - `npx markdownlint-cli2` on the changed `.md` files, passed as explicit paths. Confirm "Linting: N files" with N > 0.
- [ ] **Step 4: Commit**
  - `fix(providers-openai): SMA-962 document gpt-6-luna and the responses api`
  - `fix(providers): SMA-962 use a current model in the litellm fallback example`
  - `docs(docs): SMA-962 use gpt-6-luna on the responses api in the book`

### Task 6: Verification

- [ ] **Step 1:** Run the CLAUDE.md CI gates: fmt, clippy, `cargo test --workspace --all-features`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`. Expected: all pass.
- [ ] **Step 2:** Run this grep. Expected: no hit.

  ```
  git grep -nE 'gpt-5-mini|"gpt-5"|gpt-4o|gpt-4\.1|"o[13]' -- docs/book/src 'crates/*/README.md' 'crates/*/examples' crates/paigasus-helikon-cli/src crates/paigasus-helikon-providers-openai/src/lib.rs crates/paigasus-helikon-providers-litellm/src/lib.rs
  ```

- [ ] **Step 3 (Sven, with the key):** the live tests, the three examples (`budget_assistant_openai`, `multi_agent_triage`, `streaming_console`) and one CLI agent with a tool. The coordinator gives the exact commands.
- [ ] **Step 4 (coordinator):** File the four follow-up issues from the spec in the Linear project `Paigasus Helikon`, related to SMA-962.
