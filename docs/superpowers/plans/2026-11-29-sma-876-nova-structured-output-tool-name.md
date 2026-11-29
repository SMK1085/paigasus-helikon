# SMA-876 Nova structured-output tool name: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Structured output on Bedrock Nova 1 models ends with `Finish { Stop }` and the JSON as text, because the synthesized tool gets a name that Nova does not change.

**Architecture:** One crate-private constant (`SYNTHESIZED_TOOL_NAME`) changes from `__paigasus_structured_output__` to `paigasus_structured_output`. The old name stays reserved as `LEGACY_SYNTHESIZED_TOOL_NAME`. The stream translator keeps its exact name match and gets a true error message. A CAPTURED Nova Pro stream replays through the real `BedrockModel` in the conformance suite.

**Tech Stack:** Rust, `aws-sdk-bedrockruntime`, `insta` snapshots, the `provider-stream-conformance` test crate.

**Spec:** `docs/superpowers/specs/2026-11-29-sma-876-nova-structured-output-tool-name-design.md`

## Global Constraints

- New name: `paigasus_structured_output`. Legacy name: `__paigasus_structured_output__`.
- The translator matches `SYNTHESIZED_TOOL_NAME` exactly. No underscore strip, no match on the legacy name.
- Commit titles: `<type>(providers): SMA-876 <lowercase verb> ...`. The scope `providers-bedrock` is not allowed. Spec and plan commits: `docs(spec): ...` and `docs(plan): ...`.
- No version bump, no CHANGELOG edit.
- Run `cargo fmt --all` before each commit. Work in the foreground; do not background long cargo runs. Do not end until each command has its terminal status.
- Git safety: never run `git checkout`, `git switch`, `git reset`, `git stash`, `git rebase` or any command that moves HEAD or a branch. Use only `git add <explicit paths>` and `git commit`. Never `git add -A` or `git add .` (`.env` is not ignored).
- Each commit message ends with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Work dir: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-876`. Use absolute paths under it for every file edit.

## Review Focus

1. A model that calls a *different* tool than the forced one, in synthesis mode with no synthesized block: the error must name the returned tool, not claim that both fired. Pinned in Task 1.
2. A user tool named with the legacy name, on the forced path and on the typed path: rejected, and the error names the legacy name. Pinned in Task 2.
3. A history that holds a call to the legacy placeholder name (an old stored session) must still translate. Pinned in Task 2 (`claude_accepts_reserved_name_from_history` keeps a legacy-name case).
4. A snapshot diff that changes anything other than the name string. Guarded in Task 2 by a sed-only edit plus a diff check.
5. The Nova capture with a JSON input split over one delta: the text must parse as JSON and equal the captured input. Pinned in Task 3.

---

### Task 1: A true error when the model calls a different tool

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (struct `StreamTranslator`, the `ContentBlockStart::ToolUse` arm, `finish_events`, tests module)

**Interfaces:**
- Produces: field `first_real_tool_name: Option<String>` on `StreamTranslator`. Error texts (exact):
  - only a real tool: `bedrock stream: structured-output synthesis: the model called tool '{name}' instead of the structured-output tool '{SYNTHESIZED_TOOL_NAME}'`
  - both: `bedrock stream: structured-output synthesis: model fired both a real tool and the synthesized output tool '{SYNTHESIZED_TOOL_NAME}'`

- [ ] **Step 1: Write the failing tests** in the `tests` module of `stream.rs`, next to `both_tools_fired_produces_error`:

```rust
/// Nova 1 strips leading underscores (SMA-876). The translator matches the
/// name exactly, so the renamed block is a real tool, and the error names it.
#[test]
fn a_renamed_synthesized_tool_is_a_real_tool_and_the_error_names_it() {
    for returned in ["paigasus_structured_output__", "__paigasus_structured_output__", "search"] {
        let out = run(true, vec![
            tool_use_start(0, "tu_x", returned),
            tool_delta(0, "{\"a\":1}"),
            message_stop(StopReason::ToolUse),
            metadata(10, 5, None),
        ]);
        let msg = out.iter().find_map(|r| r.as_ref().err()).map(|e| e.to_string())
            .unwrap_or_else(|| panic!("expected an error for {returned}; got {out:?}"));
        assert!(msg.contains(&format!("the model called tool '{returned}' instead of")), "{msg}");
        assert!(msg.contains(SYNTHESIZED_TOOL_NAME), "{msg}");
        assert!(!msg.contains("both"), "{msg}");
    }
}
```

Extend `both_tools_fired_produces_error`: assert the error string contains `"model fired both a real tool"` and `SYNTHESIZED_TOOL_NAME`.

Note: in this task the constant still holds the old value, so the `"__paigasus_structured_output__"` loop value is the synthesized tool and produces no error. Use only `"paigasus_structured_output__"` and `"search"` in this task. Task 2 adds the legacy value to the loop.

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock --lib stream::tests` — Expected: FAIL (message says "both").
- [ ] **Step 3: Implement.** In the `ToolUse` arm, in the `real_tool_fired = true` branch, set `first_real_tool_name` if it is `None`. In `finish_events`, in the `synthesizing && real_tool_fired` branch, pick the message by `self.synthesized_block_index.is_none()`. Use the constant via `format!`/`anyhow!` in both messages; no hard-coded name.
- [ ] **Step 4: Run** the same command — Expected: PASS. Then `cargo test -p paigasus-helikon-providers-bedrock` — Expected: PASS.
- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/src/stream.rs
git commit -m "fix(providers): SMA-876 name the returned tool when structured output gets a different tool"
```

---

### Task 2: Rename the reserved tool and keep the old name reserved

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/tools.rs` (constant, doc at lines 12-14, `partition_tools` doc 75-77 and check 86-90, tests near 217 and 369)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/stream.rs` (doc comments at ~74 and ~108; Task 1 test loop)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/mod.rs` (doc at ~180; literals at ~1583, ~1735)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/native.rs` (doc at ~42)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/tool_choice_none.rs` (tests at 340, 342, 351, 373, 449)
- Modify: the ten `.snap` files in `crates/paigasus-helikon-providers-bedrock/src/translate/snapshots/` that `git grep -l __paigasus_structured_output__` lists
- Modify: `crates/paigasus-helikon-providers-bedrock/README.md` (line ~100 section "Structured output and the schema rewriter", line ~156 placeholder)

**Interfaces:**
- Consumes: Task 1 messages.
- Produces: `pub const SYNTHESIZED_TOOL_NAME: &str = "paigasus_structured_output";` and `pub const LEGACY_SYNTHESIZED_TOOL_NAME: &str = "__paigasus_structured_output__";` in `translate/tools.rs` (keep the existing visibility style of the module). Reserved-name error text: `tool name '{def.name}' is reserved by the Bedrock provider for structured-output synthesis`.

- [ ] **Step 1: Write the failing tests** in `translate/tools.rs`:
  - `legacy_reserved_name_returns_error`: like `reserved_name_returns_error`, with `LEGACY_SYNTHESIZED_TOOL_NAME`; assert `Err` and that the message contains `'__paigasus_structured_output__'`.
  - `legacy_reserved_name_is_rejected_for_a_typed_tool`: like `reserved_name_is_rejected_for_a_typed_tool`, with the legacy name.
  - `reserved_names_are_distinct`: `assert_eq!(SYNTHESIZED_TOOL_NAME, "paigasus_structured_output"); assert!(!SYNTHESIZED_TOOL_NAME.starts_with('_'));`
  - In `stream.rs`, add `"__paigasus_structured_output__"` (use `LEGACY_SYNTHESIZED_TOOL_NAME`) to the loop of `a_renamed_synthesized_tool_is_a_real_tool_and_the_error_names_it`.
  - In `tool_choice_none.rs`: change `claude_rejects_reserved_user_tool_name` (line ~351) to use `SYNTHESIZED_TOOL_NAME`, and add `claude_rejects_legacy_reserved_user_tool_name` with the legacy name. Change lines ~340/342 to `SYNTHESIZED_TOOL_NAME`, and add a second history case with `LEGACY_SYNTHESIZED_TOOL_NAME` that asserts the same pass-through. Change line ~373 to `SYNTHESIZED_TOOL_NAME`. Change line ~449 to `SYNTHESIZED_TOOL_NAME`.
- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-bedrock --lib` — Expected: FAIL (`reserved_names_are_distinct`, the legacy tests, and the changed comparisons).
- [ ] **Step 3: Implement.** Set the constant, add the legacy constant, make `partition_tools` reject either name and print `def.name`. Update the doc comments listed above to name the new name (and mention that the legacy name stays reserved where the doc lists reserved names). Replace the two hard-coded literals in `translate/mod.rs` tests (`json!({"tool": {"name": "__paigasus_structured_output__"}})` and `vec!["__paigasus_structured_output__".to_owned()]`) with `SYNTHESIZED_TOOL_NAME`.
- [ ] **Step 4: Update the snapshots by sed only**, so the only diff is the name:

```bash
cd /Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-876 || exit 1
git grep -l '__paigasus_structured_output__' -- crates/paigasus-helikon-providers-bedrock/src/translate/snapshots | xargs sed -i '' 's/__paigasus_structured_output__/paigasus_structured_output/g'
git diff --stat -- crates/paigasus-helikon-providers-bedrock/src/translate/snapshots   # expect exactly 10 files
git diff -U0 -- crates/paigasus-helikon-providers-bedrock/src/translate/snapshots | grep '^[-+] ' | sed 's/__paigasus_structured_output__/X/;s/paigasus_structured_output/X/' | sort | uniq -c   # every - line must have a matching + line
```

- [ ] **Step 5: README.** In "Structured output and the schema rewriter", name the reserved tool `paigasus_structured_output`, and say that a user tool with that name or with the legacy name `__paigasus_structured_output__` is rejected when the provider sends the tools. Do not write "always". In the placeholder paragraph, name `paigasus_structured_output`.
- [ ] **Step 6: Run** `cargo test -p paigasus-helikon-providers-bedrock` — Expected: PASS, with no `.snap.new` files (`git status --porcelain | grep snap.new` prints nothing). Then:

```bash
git grep -n '__paigasus_structured_output__' -- crates/paigasus-helikon-providers-bedrock
```

Expected: only the `LEGACY_SYNTHESIZED_TOOL_NAME` definition, doc lines that name it as legacy, and the README sentence. Also `git grep -n '__paigasus_structured_output__' -- docs/book` prints nothing.
- [ ] **Step 7: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/src crates/paigasus-helikon-providers-bedrock/README.md
git commit -m "fix(providers): SMA-876 rename the bedrock structured-output tool so nova keeps its name"
```

---

### Task 3: A fixture test from a CAPTURED Nova Pro stream

**Files:**
- Create: `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_structured_output.raw` (copy of the capture, byte-exact)
- Create: `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_structured_output.request.json` (copy, byte-exact)
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (`mod bedrock`)

**Interfaces:**
- Consumes: Task 2 constant value `paigasus_structured_output` (the conformance crate sees only the public API; it uses the literal, and the capture holds the literal).
- Produces: `const NOVA_PRO_SO_EVENTS: [(&str, &str); 6]`, `const NOVA_PRO_SO_RAW: &[u8]`, and a model builder that takes a model id. Keep `build_model_against(base_url)` for the existing callers; add `build_model_against_id(base_url: &str, model_id: &str) -> BedrockModel` and make `build_model_against` call it with `"anthropic.claude-sonnet-4-6"`. The twin in `src/eventstream.rs` does not change (its region and credentials do not change).

- [ ] **Step 1: Copy the capture**

```bash
S=/private/tmp/claude-501/-Users-smaschek-dev-paigasus-paigasus-helikon/763a2291-155a-4289-a9a1-6d931dcd8e26/scratchpad/sma876/out
W=/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-876/tests/provider-stream-conformance/fixtures/bedrock
cp "$S/03_eu.amazon.nova-pro-v1_0_paigasus_structured_output_n_1.raw" "$W/nova_pro_structured_output.raw"
cp "$S/03_eu.amazon.nova-pro-v1_0_paigasus_structured_output_n_1.request.json" "$W/nova_pro_structured_output.request.json"
wc -c < "$W/nova_pro_structured_output.raw"            # expect 1277
shasum -a 256 "$W/nova_pro_structured_output.raw"      # expect 52dc8fc4d40047d63951b8140f37938a728bbea44005da2940cd1a2acab5877a
```

- [ ] **Step 2: Add the table**, byte for byte (these are the decoded payloads of the capture):

```rust
const NOVA_PRO_SO_EVENTS: [(&str, &str); 6] = [
    ("messageStart", r##"{"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP","role":"assistant"}"##),
    ("contentBlockStart", r##"{"contentBlockIndex":0,"p":"abcdefghijklmnopqrstuvwxyzABCDEF","start":{"toolUse":{"name":"paigasus_structured_output","toolUseId":"tooluse_gcAg0ln5MQH7pdJ4QWqV2r"}}}"##),
    ("contentBlockDelta", r##"{"contentBlockIndex":0,"delta":{"toolUse":{"input":"{\"city\":\"Paris\",\"population\":2148000}"}},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQR"}"##),
    ("contentBlockStop", r##"{"contentBlockIndex":0,"p":"abcdefghijklm"}"##),
    ("messageStop", r##"{"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ","stopReason":"tool_use"}"##),
    ("metadata", r##"{"metrics":{"latencyMs":545},"p":"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ01234","usage":{"inputTokens":418,"outputTokens":31,"serverToolUsage":{},"totalTokens":449}}"##),
];
```

- [ ] **Step 3: Write the guard test** `nova_pro_structured_output_events_are_the_capture_frames`, modelled on `zero_arg_events_are_the_capture_frames`: `decode_frames(NOVA_PRO_SO_RAW)` has 6 entries and equals the table.
- [ ] **Step 4: Write the replay test** `nova_pro_structured_output_ends_with_stop_and_json_text` (`#[tokio::test]`). Serve `NOVA_PRO_SO_EVENTS` through `frame_raw` with `Ending::Clean` and the Bedrock content type, the way `script()` builds a `Script`. Build the model with `build_model_against_id(&server.base_url(), "eu.amazon.nova-pro-v1:0")`. Send a `ModelRequest` with one user message and `response_format = Some(ResponseFormat::JsonSchema { name: "City".into(), schema: <the request's inputSchema.json>, strict: false })`. Collect the stream. Assert:
  - no `Err` item,
  - no `ModelEvent::ToolCallDelta`,
  - the joined `TokenDelta` text equals `{"city":"Paris","population":2148000}` and parses with `serde_json::from_str::<serde_json::Value>`,
  - the last event is `ModelEvent::Finish { reason: FinishReason::Stop }`.
- [ ] **Step 5: Provenance doc comment** on the guard test, in the same form as the zero-arg guard:
  - CAPTURED from `https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.amazon.nova-pro-v1%3A0/converse-stream`, signed with botocore SigV4, inference profile `eu.amazon.nova-pro-v1:0`, on 2026-11-29 at 16:50:00 UTC (file time of the capture). Request: `tests/provider-stream-conformance/fixtures/bedrock/nova_pro_structured_output.request.json`. File: 1277 bytes, SHA-256 `52dc8fc4d40047d63951b8140f37938a728bbea44005da2940cd1a2acab5877a`. It is the first of three Nova Pro calls with this name in the SMA-876 probe.
  - Finding: Nova Pro returns the name `paigasus_structured_output` unchanged; with `__paigasus_structured_output__` it returned `paigasus_structured_output__` (SMA-876).
  - The probe request is not the request that the provider sends: the tool description differs (`Return the answer.`), and the provider applies the Nova schema rewrite and its inference config.
  - `.raw` file: Removed: nothing. Added: nothing. Changed: nothing.
  - Served script (on the replay test): the suite encodes the prelude, the header block and the CRCs again; header order `:message-type`, `:event-type`, `:content-type`, where the capture has `:event-type`, `:content-type`, `:message-type`. Payload bytes unchanged.
- [ ] **Step 6: Run** `cargo test -p provider-stream-conformance --test conformance bedrock` (check the package name in `tests/provider-stream-conformance/Cargo.toml`) — Expected: PASS. Mutation check: temporarily change the table's tool name to `paigasus_structured_output__` in a scratch edit, run the replay test, confirm it FAILS, then revert the edit.
- [ ] **Step 7: Commit**

```bash
git add tests/provider-stream-conformance/fixtures/bedrock/nova_pro_structured_output.raw tests/provider-stream-conformance/fixtures/bedrock/nova_pro_structured_output.request.json tests/provider-stream-conformance/tests/conformance.rs
git commit -m "test(providers): SMA-876 replay a captured nova pro structured-output stream"
```

---

### Task 4 (controller, not a subagent): full gates and live checks

- [ ] Run every CI gate from CLAUDE.md "Common commands" (fmt, clippy `--all-features --all-targets -D warnings`, `cargo test --workspace --all-features`, docs with `-D warnings`, doc coverage, markdownlint). Expected: all pass.
- [ ] Live runs (AWS profile `maip-dev-admin`, `eu-central-1`): `cargo test -p paigasus-helikon-providers-bedrock --test live structured_output_synthesis -- --ignored --nocapture` with `BEDROCK_MODEL_ID` set to each of `eu.amazon.nova-pro-v1:0`, `eu.amazon.nova-lite-v1:0`, `eu.amazon.nova-micro-v1:0`, `eu.amazon.nova-2-lite-v1:0`; and `structured_output_finalizing_turn_after_tool_round` once on a Claude Sonnet 5.5 `eu.` profile. Check `skip_if_missing_env` in `tests/live.rs` for the env names first. Record the results for the PR body.
- [ ] File the two follow-up Linear issues from the spec ("Follow-ups") in project `Paigasus Helikon`, and name them in the PR body.
- [ ] Commit the spec and the plan: `docs(spec): SMA-876 ...` and `docs(plan): SMA-876 ...`.
