# SMA-958 CancelOnItem captures Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Serve `CancelOnItem` for `anthropic` from a real capture, move
`openai/chat` to `DECLINED`, and give `litellm` a new `UNCAPTURED` reason and
follow-up (SMA-961).

**Architecture:** Test-crate change only (`tests/provider-stream-conformance`).
A new `CancelTrigger::FirstNonBlankToken` lands on the anthropic
synthesized-output batch at `message_stop`. The pinned tables in
`src/declines.rs` and the fake subjects in the `src/lib.rs` test module change
together, because the fakes read the real tables.

**Tech Stack:** Rust, tokio tests, the suite's `PacedServer`.

**Spec:** `docs/superpowers/specs/2026-12-17-sma-958-cancel-on-item-captures-design.md`

## Global Constraints

- No change to any production crate (`crates/**`). The mutation check edits
  `crates/paigasus-helikon-providers-anthropic/src/model.rs:190` only
  temporarily and restores it before any commit.
- Commit type `test(providers)` for code, `docs(plan)` / `docs(specs)` for docs.
  Commit subject: `<type>(<scope>): SMA-958 <lowercase verb> ...`. End each
  commit message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- `git add` with explicit paths only. Never `git add -A` (`.env` is not ignored).
- Reasons in subject code are literal strings, copied by hand from
  `src/declines.rs`. Never look them up from the tables.
- The new literals, exactly:
  - openai/chat `DECLINED`: `"the API sends one delta field per chunk and usage in its own chunk"`
  - litellm `UNCAPTURED`: `"no probed backend gave two items from one chunk"`, follow-up `"SMA-961"`
- Every `tracing` macro needs a `target:` (workspace lint). This plan adds none.
- Scratchpad sources (read only):
  `/private/tmp/claude-501/s/304554438821/scratchpad/sma958/` (`out/`, `req/`,
  `capture*.sh`, `lib.sh`, `summ.py`, `litellm_config*.yaml`).
- Work synchronously in the foreground. Do not background a cargo run. Do not
  end a task until its commands have a final status.
- Never run git commands that move HEAD or switch branches. Work only in
  `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-958`.

## Review Focus

1. A trigger that matches a blank or whitespace-only `TokenDelta` would cancel
   before the batch and pass with no test value. Pinned by Task 1's unit tests
   and Task 2's guard item 4.
2. A fixture byte drift (trailing spaces inside the `data:` lines, the final
   blank line) makes the script differ from the capture. Pinned by Task 2's
   byte-for-byte test against the SHA-256 in the spec.
3. A fake that declares a trigger for a declined pair trips the stale-trigger
   check. Pinned by Task 3 (`a_conforming_subject_passes` stays green).
4. An unused test constant after the table edits (for example
   `ON_ITEM_UNCAPTURED`) fails clippy `-D warnings`. Pinned by Task 5's clippy
   run.
5. The anthropic `MODEL_ID` moving onto the reject list would turn the
   scenario into a confusing `Timeout`. Pinned by the `MODEL_ID` doc in Task 2
   (no test; a doc is the agreed guard).

---

### Task 1: `CancelTrigger::FirstNonBlankToken`

**Files:**
- Modify: `tests/provider-stream-conformance/src/lib.rs` (enum at ~line 139,
  `matches` at ~line 148, the doc above the enum, the `tests` module)

**Interfaces:**
- Produces: `CancelTrigger::FirstNonBlankToken`. `matches` returns true for
  `ModelEvent::TokenDelta { text }` when `!text.trim().is_empty()`.

- [ ] **Step 1: Write the failing test** in the `tests` module of `src/lib.rs`:

```rust
#[test]
fn first_non_blank_token_skips_blank_deltas() {
    let t = CancelTrigger::FirstNonBlankToken;
    assert!(!t.matches(&ModelEvent::TokenDelta { text: String::new() }));
    assert!(!t.matches(&ModelEvent::TokenDelta { text: " \n".into() }));
    assert!(t.matches(&ModelEvent::TokenDelta { text: "{}".into() }));
    assert!(!t.matches(&ModelEvent::ToolCallDelta {
        call_id: "c".into(),
        name: Some("n".into()),
        args_delta: String::new(),
    }));
}
```

Adjust the `ToolCallDelta` field types to the real definition in
`crates/paigasus-helikon-core` if they differ.

- [ ] **Step 2: Run it and see it fail to compile**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --lib first_non_blank_token`
Expected: error, no variant `FirstNonBlankToken`.

- [ ] **Step 3: Add the variant and its `matches` arm.** Variant doc:
  "The first `ModelEvent::TokenDelta` whose text is not empty after trimming
  whitespace." Extend the enum doc: anthropic uses this variant, because its
  synthesized-output stream first gives a blank `TokenDelta("")`.

- [ ] **Step 4: Run the test and see it pass**

Run: same command. Expected: 1 passed.

- [ ] **Step 5: Commit**

```bash
git add tests/provider-stream-conformance/src/lib.rs
git commit -m "test(providers): SMA-958 add the first non-blank token cancel trigger"
```

### Task 2: anthropic serves `CancelOnItem`

**Files:**
- Create: `tests/provider-stream-conformance/fixtures/anthropic/structured_zero_props.raw`
  (copy of `out/anthropic_structured_zero_props.raw`, byte for byte)
- Create: `tests/provider-stream-conformance/fixtures/anthropic/structured_zero_props.request.json`
  (copy of `req/anthropic_structured_zero_props.json`, byte for byte)
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (`mod anthropic`, ~3341-4540)
- Modify: `tests/provider-stream-conformance/src/declines.rs` (remove the anthropic `CancelOnItem` row)
- Modify: `tests/provider-stream-conformance/src/lib.rs` (`Subject::conforming("anthropic")`)

**Interfaces:**
- Consumes: `CancelTrigger::FirstNonBlankToken` (Task 1).
- Produces: `const STRUCTURED_EVENTS: [(&str, &str); 7]`,
  `const STRUCTURED_RAW: &[u8]` in `mod anthropic`.

- [ ] **Step 1: Copy the two fixture files** with `cp`. Check:
  `shasum -a 256 .../structured_zero_props.raw` gives
  `e47697ea25958199803071cb7e863d181a70e27b462dfd2350bacb16e5162b0e`, and
  `wc -c` gives 1405.

- [ ] **Step 2: Write the failing tests** in `mod anthropic`, modelled on
  `openai_responses::cancel_on_item_script_gates_after_the_trigger_chunk`:

  - `structured_zero_props_script_is_the_capture_byte_for_byte`:
    `script(Scenario::CancelOnItem)` has 7 chunks, and `chunks.concat()` equals
    `STRUCTURED_RAW`. Its doc comment is the provenance: CAPTURED from
    `https://api.anthropic.com/v1/messages`, model `claude-haiku-5-5`, header
    `anthropic-version: 2023-06-01`, 2026-12-17 22:29:10 UTC, 1405 bytes, the
    SHA-256 above, the request file path, no header in the file (the SMA-860
    `.raw` convention, see `.gitattributes`), the subject's user message
    differs from the capture's and the suite does not read the request body,
    and "Removed: nothing. Added: nothing. Changed: nothing."
  - `cancel_on_item_script_gates_after_the_trigger_chunk`:
    `ending == Ending::Clean`; `gate_after == Some(i + 1)` where `i` is the
    position of the chunk that contains `b"\"type\":\"message_stop\""`; every
    chunk before `i` does not contain `b"text_delta"`; every chunk before `i`
    that contains `b"partial_json"` contains `b"\"partial_json\":\"\""`.

- [ ] **Step 3: Run them and see them fail**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --test conformance anthropic::`
Expected: compile error or failure (`CancelOnItem` returns `None` today).

- [ ] **Step 4: Implement**
  - `STRUCTURED_EVENTS`: the seven (event, payload) pairs of the raw file,
    payloads byte for byte (keep the trailing spaces). Build the chunks with the
    existing `captured_frame`. `STRUCTURED_RAW = include_bytes!("../fixtures/anthropic/structured_zero_props.raw")`.
  - `script`: the `CancelOnItem` arm returns the seven chunks,
    `gate_after: Some(7)`, `Ending::Clean`. The arm comment says: the `{}`
    text and `Finish` come from one `consume(MessageStop)` call
    (`terminal_events` in `crates/paigasus-helikon-providers-anthropic/src/stream.rs`);
    the gate after the last chunk holds only the end of the body.
  - `request`: for `CancelOnItem`, set `req.model_settings.response_format` to
    `ResponseFormat::JsonSchema { name: "empty_result".into(), schema: json!({"type":"object","properties":{}}), strict: false }`.
    No tools, no `tool_choice`. Add `ResponseFormat` to the `use` line.
  - `MODEL_ID` doc: the id must be one the crate accepts AND one that selects
    the `ForcedTool` path (not on the reject list in
    `crates/paigasus-helikon-providers-anthropic/src/policy.rs`); a model on
    that list makes `CancelOnItem` fail with a `Timeout` whose text points at
    the trigger.
  - `cancel_trigger`: `Some(CancelTrigger::FirstNonBlankToken)`.
  - `stream`: remove the `Uncaptured` early return for `CancelOnItem`.
  - `encodes_stop_reason`, `fixture_finish_reason` (`None`),
    `fixture_channel_order` and `fixture_calls` (`&[]`) need no change; check
    that each one covers `CancelOnItem` as served.
  - `src/declines.rs`: remove the anthropic `CancelOnItem` row.
  - `src/lib.rs` `Subject::conforming("anthropic")`: remove
    `ON_ITEM_UNCAPTURED` from its uncaptured list. Keep the trigger derivation
    as it is in this task. Run the two tests that use this fake (`lib.rs`
    ~2441 and ~2940) and confirm that they still fail for the reason they test.

- [ ] **Step 5: Run the anthropic tests and the suite's lib tests**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance`
Expected: all pass, including `anthropic::conforms` (the `assert_conforms`
test of the subject). If the anthropic subject fails `CancelOnItem`, STOP and
report to Sven (spec, "Outcomes").

- [ ] **Step 6: Mutation check (do not commit it)**

Delete the line `if cancel.is_cancelled() { return; }` at
`crates/paigasus-helikon-providers-anthropic/src/model.rs:190`. Run
`cargo test -p paigasus-helikon-provider-stream-conformance --test conformance anthropic::conforms`. Expected: it fails with
`FinishOnCancel`. Save the failure lines to
`/private/tmp/claude-501/s/304554438821/scratchpad/sma958/mutation.txt`.
Restore the line with `git checkout -- crates/paigasus-helikon-providers-anthropic/src/model.rs`.
Check that `git status --short crates/` is empty.

- [ ] **Step 7: Commit**

```bash
git add tests/provider-stream-conformance/fixtures/anthropic/structured_zero_props.raw \
  tests/provider-stream-conformance/fixtures/anthropic/structured_zero_props.request.json \
  tests/provider-stream-conformance/tests/conformance.rs \
  tests/provider-stream-conformance/src/declines.rs \
  tests/provider-stream-conformance/src/lib.rs
git commit -m "test(providers): SMA-958 serve cancel-on-item for anthropic from a structured-output capture"
```

### Task 3: openai/chat moves to `DECLINED`

**Files:**
- Modify: `tests/provider-stream-conformance/src/declines.rs`
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (`mod openai_chat`, `stream` at ~2297)
- Modify: `tests/provider-stream-conformance/src/lib.rs` (fakes at ~2050-2100, the test at ~3638)

**Interfaces:**
- Consumes: nothing new.

- [ ] **Step 1: Edit the tables.** Remove the openai/chat `CancelOnItem` row
  from `UNCAPTURED`. Add the `DECLINED` row with the comment from the spec
  ("The OpenAI API sends one delta field per chunk ..."; six tool-call turns on
  four models and four text turns on two models).

- [ ] **Step 2: Run the lib tests and see them fail**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance --lib`
Expected: `a_conforming_subject_passes` fails ("unexpected uncaptured of
CancelOnItem" or "pinned as declined").

- [ ] **Step 3: Fix the fakes**
  - Add `const ON_ITEM_CHAT_DECLINE: (Scenario, &str) = (Scenario::CancelOnItem, "the API sends one delta field per chunk and usage in its own chunk");`
  - `"openai/chat"`: declines `[THINKING_DECLINE, CHAT_REASONING_DECLINE, ON_ITEM_CHAT_DECLINE]`, uncaptured `[PARALLEL_UNCAPTURED]`.
  - The trigger: `Some(FirstUsage)` only when `CancelOnItem` is in neither
    `declines` nor `uncaptured`.
  - Remove `ON_ITEM_UNCAPTURED` if nothing uses it any more.
  - Update the doc comments that describe the fakes' `CancelOnItem` state,
    and the doc of `known_gap_for_an_unserved_pair_is_stale` (~3638): the
    subject now declines the pair. Check that the test still panics with its
    expected text; if the text changes, the test's purpose (a row for an
    unserved pair is stale) must stay.

- [ ] **Step 4: Edit the subject.** In `mod openai_chat`, `stream` returns
  `Outcome::Declined("the API sends one delta field per chunk and usage in its own chunk")`
  for `CancelOnItem`, with a comment that cites the SMA-958 design, "The
  probes". Update the `script` arm comment (`// Not served: see the reason in
  `stream`.`) only if it says "uncaptured".

- [ ] **Step 5: Run the suite**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance`
Expected: all pass.

- [ ] **Step 6: Commit**

```bash
git add tests/provider-stream-conformance/src/declines.rs \
  tests/provider-stream-conformance/tests/conformance.rs \
  tests/provider-stream-conformance/src/lib.rs
git commit -m "test(providers): SMA-958 decline cancel-on-item for openai chat with probe evidence"
```

### Task 4: litellm reason, probe record and docs

**Files:**
- Modify: `tests/provider-stream-conformance/src/declines.rs` (litellm row and the comment above the `CancelOnItem` rows)
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (`mod litellm`, `stream` at ~2998)
- Modify: `tests/provider-stream-conformance/src/lib.rs` (crate doc at lines 18-21)
- Create: `docs/superpowers/probes/2026-12-17-sma-958-cancel-on-item-probes/` with
  `README.md`, the scripts `capture.sh`, `capture2.sh`, `capture3.sh`,
  `capture4.sh`, `lib.sh`, `summ.py`, `litellm_config.yaml`,
  `litellm_config_r3.yaml`, and `requests/` (all `req/*.json`)

- [ ] **Step 1: litellm.** In `UNCAPTURED`, the litellm row becomes
  `("litellm", Scenario::CancelOnItem, "no probed backend gave two items from one chunk", "SMA-961")`.
  The subject's `stream` returns `Outcome::Uncaptured` with the same literal.
  Rewrite the comment above the remaining `CancelOnItem` row: the litellm
  loop can batch, but no probed backend (Gemini and Anthropic, 2026-12-17)
  gave a batch through LiteLLM 1.98.0; SMA-961.

- [ ] **Step 2: Crate doc.** In `src/lib.rs` lines 18-21, cite the SMA-958
  design next to the SMA-900 design, in the same style.

- [ ] **Step 3: Probe record.** Copy the files. Check that no copied file
  contains a key: `grep -rlE "sk-ant-|sk-proj-|AIza" <dir>` prints nothing
  (`sk-1234` is the local LiteLLM master key and is allowed). `README.md` has a
  table built from `out/*.meta`: probe name, endpoint, model on the wire (from
  the body), UTC time, HTTP status, bytes, SHA-256, and one result column (batch
  or no batch, with the shape). Say that the raw bodies are not committed,
  except the anthropic capture, which is the fixture. Say that the scripts read
  the repo `.env` and that Sven ran them.

- [ ] **Step 4: Run the suite and the Markdown lint**

Run: `cargo test -p paigasus-helikon-provider-stream-conformance`
Expected: all pass.
Run (from the main checkout's node_modules, explicit path):
`npx --prefix /Users/smaschek/dev/paigasus/paigasus-helikon markdownlint-cli2 docs/superpowers/probes/2026-12-17-sma-958-cancel-on-item-probes/README.md`
Expected: "0 issues". Note: `docs/superpowers/**` is excluded by the config, so
also confirm the summary line; an exclusion is acceptable.

- [ ] **Step 5: Commit**

```bash
git add tests/provider-stream-conformance/src/declines.rs \
  tests/provider-stream-conformance/tests/conformance.rs \
  tests/provider-stream-conformance/src/lib.rs \
  docs/superpowers/probes/2026-12-17-sma-958-cancel-on-item-probes
git commit -m "test(providers): SMA-958 give the litellm cancel-on-item row the probe result"
```

### Task 5: Full verification

**Files:** none changed unless a gate fails.

- [ ] **Step 1: Run the CI gates that this change can affect**

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-provider-stream-conformance
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-provider-stream-conformance --no-deps
bash scripts/check-book-sync.sh
```

Expected: each exits 0.

- [ ] **Step 2: Check the scope**

Run: `git diff --stat origin/main...HEAD` and `git status --short`.
Expected: only `tests/provider-stream-conformance/**`,
`docs/superpowers/specs/...sma-958...`, `docs/superpowers/plans/...sma-958...`
and `docs/superpowers/probes/2026-12-17-sma-958-...`. No `crates/**`. Working
tree clean.

- [ ] **Step 3: Confirm the mdBook needs no edit**

Run: `git grep -n "CancelOnItem\|CancelTrigger" docs/book/src`
Expected: no output.
