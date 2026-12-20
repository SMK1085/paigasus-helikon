# SMA-836 Open-Round Text Join Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** In the Anthropic and Bedrock request translators, any non-empty assistant message inside an open tool round joins that round, so the request has no user turn that lacks a result.

**Architecture:** One condition goes away in each `AssistantMessage` arm ("all blocks are tool uses or thinking/reasoning"). The existing join path of SMA-834 (Anthropic) and SMA-824 (Bedrock) then also takes text and mixed messages. The top-level form (`AssistantMessage(text)` then `ToolCall`) needs no own change.

**Tech Stack:** Rust, `serde_json`, `insta`, `tracing`, `tokio` (live tests).

**Spec:** `docs/superpowers/specs/2026-12-20-sma-836-open-round-text-design.md`

## Global Constraints

- Work synchronously in the foreground. Do not end a step until the command has a final status. Do not start `cargo` in the background.
- Do not run any git command that moves `HEAD` or changes branches (`checkout`, `switch`, `reset`, `rebase`, `merge`, `stash`). Only `git add <explicit paths>` and `git commit`. Never `git add -A`.
- Worktree root: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-836`. Use absolute paths under it for every file edit.
- Commit messages: `fix(providers): SMA-836 <lowercase subject>` or `test(providers): SMA-836 ...` / `docs(providers): SMA-836 ...`. The scope `providers-bedrock` is not in `.versionrc`; use `providers`. End each message with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Every `tracing` macro needs an explicit `target:` (workspace lint `tests/workspace-lints`).
- Code comments and docs are in ASD-STE100 Simplified Technical English (short sentences, active voice, approved words), as the existing comments in these files are.
- No hand version bump, no CHANGELOG edit (release-plz does both).
- Before each commit: `cargo fmt --all` and `cargo clippy -p <crate> --all-features --all-targets -- -D warnings` clean.

## Review Focus

1. A history where the open round is answered before the text message (`[t1], r1, text b`) must keep today's output. Pinned by `text_assistant_after_answered_round_starts_new_turn` (Task 1).
2. Text that joins a tentative thinking-only message must survive the rollback and land in the earlier round. Pinned by `text_joins_tentative_thinking_message` (Task 2).
3. A joined message whose own call lands after the round closes must lose its thinking block but keep its text. Pinned by `mixed_join_whose_call_lands_after_the_round_drops_thinking` (Task 2).
4. A blank user message after a joined text: the request is now built and keeps the pending result. Pinned by `text_inside_open_round_then_blank_user` (Tasks 1 and 3).
5. A Bedrock joined text with its own reasoning block must keep that block through `failing_groups`. Pinned by `joined_text_keeps_its_reasoning_block` (Task 3).

---

### Task 1: Anthropic translator joins text and mixed messages

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/translate/request.rs` (`Translator::step`, `AssistantMessage` arm, about lines 345-410; `tool_use_target` and `push_tool_uses` about 512-528; tests module about 1742-1776)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/translate/mod.rs` (module `baseline` doc about line 1390, test `baseline_nested_open_round` about 1487)
- Modify: `crates/paigasus-helikon-providers-anthropic/src/translate/snapshots/paigasus_helikon_providers_anthropic__translate__baseline__baseline_nested_open_round.snap`

**Interfaces:**
- Produces: private method `Translator::push_to_open_turn(&mut self, blocks: Vec<WireBlock>)` (rename of `push_tool_uses`, same body). Task 2 uses no new name.

- [ ] **Step 1: Write the failing tests** in the `tests` module of `request.rs` (helpers `user`, `asst`, `nested`, `use_part`, `result`, `utext`, `atext`, `tu`, `tr` exist there):

```rust
#[test]
fn text_only_assistant_inside_open_round_joins_it() {
    let items = vec![
        user("q"),
        nested(vec![use_part("t1"), use_part("t2")]),
        result("t1"),
        asst("b"),
        result("t2"),
    ];
    assert_eq!(
        translate_messages(&items).messages,
        json!([
            utext("q"),
            {"role": "assistant", "content": [tu("t1"), tu("t2"), {"type": "text", "text": "b"}]},
            {"role": "user", "content": [tr("t1"), tr("t2")]},
        ])
    );
}

#[test]
fn text_assistant_after_answered_round_starts_new_turn() {
    let items = vec![user("q"), nested(vec![use_part("t1")]), result("t1"), asst("b"), user("next")];
    assert_eq!(
        translate_messages(&items).messages,
        json!([
            utext("q"),
            {"role": "assistant", "content": [tu("t1")]},
            {"role": "user", "content": [tr("t1")]},
            atext("b"),
            utext("next"),
        ])
    );
}

#[test]
fn text_inside_open_round_then_blank_user() {
    let items = vec![
        user("q"),
        nested(vec![use_part("t1"), use_part("t2")]),
        result("t1"),
        asst("b"),
        user(""),
    ];
    let out = translate_messages(&items);
    assert_eq!(
        out.messages,
        json!([
            utext("q"),
            {"role": "assistant", "content": [tu("t1"), tu("t2"), {"type": "text", "text": "b"}]},
            {"role": "user", "content": [tr("t1")]},
        ])
    );
    assert!(!out.trailing_message_dropped);
}
```

Change `mixed_assistant_inside_open_round_matches_top_level_form`: the pinned array becomes

```rust
json!([
    utext("q"),
    {"role": "assistant", "content": [tu("t1"), tu("t2"), {"type": "text", "text": "b"}, tu("t3")]},
    {"role": "user", "content": [tr("t1"), tr("t2"), tr("t3")]},
])
```

The parity assertion stays. The doc comment says: a message with text inside an open round joins the round, in both forms; the test pins the joined shape and the parity; the shape assertion is needed because parity alone does not catch a top-level text message that fails to join. The body comment "both forms must flush" becomes "both forms must join the open round".

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib translate::request::tests -- open_round text_assistant_after text_inside_open_round`
Expected: FAIL for `text_only_assistant_inside_open_round_joins_it`, `text_inside_open_round_then_blank_user` and `mixed_assistant_inside_open_round_matches_top_level_form`; PASS for `text_assistant_after_answered_round_starts_new_turn`.

- [ ] **Step 3: Implement the join**

In the `AssistantMessage` arm:
- `joins` becomes `!blocks.is_empty() && !self.pending_tool_results.is_empty() && !round_is_answered(&self.messages, &self.pending_tool_results)`. Remove `only_tool_uses`.
- Keep `thinking_only` and `saved = (thinking_only && !joins).then(...)` as they are.
- On the join path, before the append, add:

```rust
tracing::debug!(
    target: "paigasus::anthropic::translate",
    item = i,
    blocks = blocks.len(),
    "assistant message inside an open tool round joins that round",
);
```

- Rename `push_tool_uses` to `push_to_open_turn` (both call sites). Its doc and the doc of `tool_use_target` say "blocks" for the open assistant turn, not "`tool_use` blocks".
- Rewrite the arm comment: an assistant message with no blocks acts as absent (unchanged text). Any other message inside an open round (results pending, not all calls answered) joins that round, as a call does: the nested form of `Item::ToolCall`, the accumulator form of a thinking round, and a message with text (SMA-834, SMA-836). Keep the two invariants (last message is an assistant message; `pending_tool_use` is empty) and the flag sentence. Add: the join runs only where a flush would put a user turn that lacks a result right after the open assistant turn, and the API rejects that turn (SMA-836 probe), so no accepted request changes. Add: a thinking block of a joined message stays when its own block is in the same wire message; with `drop_block` this can cost the reasoning after the join point (SMA-978).
- In the doc of `translate_messages`, after "A thinking block must not go into a round that a different response made.", add one sentence: "An item that joins an open round is treated as the same response (SMA-834, SMA-836); SMA-978 tracks the cost of this under `drop_block`."

- [ ] **Step 4: Update the baseline snapshot on purpose**

In `mod.rs`, the `baseline` module doc gets a second sentence after "must not change.": "Exception: SMA-836 changed `baseline_nested_open_round`, because the API rejected the old body (a user turn without the result of `t2`)." The test `baseline_nested_open_round` gets a one-line comment with the same reason.

Run: `INSTA_UPDATE=always cargo test -p paigasus-helikon-providers-anthropic --lib baseline_nested_open_round`
Then: `git diff crates/paigasus-helikon-providers-anthropic/src/translate/snapshots/`
Expected diff: the body now has one assistant message `[tool_use t1, tool_use t2, text "b", tool_use t3]` and one user message `[tool_result t1, t2, t3]`; nothing else changes (system, tools, settings identical).

- [ ] **Step 5: Run the crate tests**

Run: `cargo test -p paigasus-helikon-providers-anthropic --all-features`
Expected: PASS, no `.snap.new` files left (`git status --short` shows none).

- [ ] **Step 6: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/request.rs crates/paigasus-helikon-providers-anthropic/src/translate/mod.rs crates/paigasus-helikon-providers-anthropic/src/translate/snapshots/paigasus_helikon_providers_anthropic__translate__baseline__baseline_nested_open_round.snap
git commit -m "fix(providers): SMA-836 let text and mixed messages join an open anthropic round"
```

### Task 2: Anthropic thinking and rollback tests, README cache note

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/translate/request.rs` (module `thinking_round_trip_tests`)
- Modify: `crates/paigasus-helikon-providers-anthropic/README.md` (the sentence after the `CacheHint` table that starts "When `after_message = i` falls inside one model response")

**Interfaces:**
- Consumes: Task 1 behavior. Helpers of `thinking_round_trip_tests`: `user`, `asst(Vec<ContentPart>)`, `call`, `result`, `use_part`, `text`, `reasoning`, `thinking(i, text, sig)`, `text_pos(i)`, `tool_pos(i, id)`, `utext`, `wtext`, `wthinking(text, sig)`, `tu`, `tr`, `amsg`, `umsg`, `messages(&[Item]) -> Value`, `without_anthropic(&[Item]) -> Vec<Item>`.

- [ ] **Step 1: Write the tests**

```rust
#[test]
fn text_joins_tentative_thinking_message() {
    let items = vec![
        user("q"),
        asst(vec![use_part("t1"), use_part("t2")]),
        asst(vec![reasoning("r"), thinking(0, "r", "SIG_FAKE_1")]),
        result("t1"),
        asst(vec![text("b")]),
        result("t2"),
    ];
    let out = messages(&items);
    assert_eq!(out, messages(&without_anthropic(&items)));
    assert_eq!(
        out,
        json!([
            utext("q"),
            amsg(vec![tu("t1"), tu("t2"), wtext("b")]),
            umsg(vec![tr("t1"), tr("t2")]),
        ])
    );
}

#[test]
fn mixed_join_with_thinking_both_forms() {
    let head = vec![user("q"), asst(vec![use_part("t1"), use_part("t2")]), result("t1")];
    let mut nested_form = head.clone();
    nested_form.push(asst(vec![
        text("b"),
        thinking(0, "T", "SIG_FAKE_1"),
        text_pos(1),
        tool_pos(2, "t3"),
        use_part("t3"),
    ]));
    nested_form.extend([result("t2"), result("t3")]);
    let mut accumulator_form = head;
    accumulator_form.push(asst(vec![
        reasoning("T"),
        text("b"),
        thinking(0, "T", "SIG_FAKE_1"),
        text_pos(1),
        tool_pos(2, "t3"),
    ]));
    accumulator_form.extend([call("t3"), result("t2"), result("t3")]);
    let expected = json!([
        utext("q"),
        amsg(vec![tu("t1"), tu("t2"), wthinking("T", "SIG_FAKE_1"), wtext("b"), tu("t3")]),
        umsg(vec![tr("t1"), tr("t2"), tr("t3")]),
    ]);
    assert_eq!(messages(&nested_form), expected);
    assert_eq!(messages(&accumulator_form), expected);
}

#[test]
fn mixed_join_whose_call_lands_after_the_round_drops_thinking() {
    let items = vec![
        user("q"),
        asst(vec![use_part("t1"), use_part("t2")]),
        result("t1"),
        asst(vec![
            reasoning("T"),
            text("b"),
            thinking(0, "T", "SIG_FAKE_1"),
            text_pos(1),
            tool_pos(2, "t3"),
        ]),
        result("t2"),
        call("t3"),
        result("t3"),
    ];
    let out = messages(&items);
    assert_eq!(out, messages(&without_anthropic(&items)));
    assert_eq!(
        out,
        json!([
            utext("q"),
            amsg(vec![tu("t1"), tu("t2"), wtext("b")]),
            umsg(vec![tr("t1"), tr("t2")]),
            amsg(vec![tu("t3")]),
            umsg(vec![tr("t3")]),
        ])
    );
}
```

If a helper signature differs from the list above (for example `wthinking` argument order), adapt the call, not the expected structure, and say so in the report.

- [ ] **Step 2: Run the tests**

Run: `cargo test -p paigasus-helikon-providers-anthropic --lib thinking_round_trip_tests`
Expected: PASS (Task 1 is in). Then prove that each test guards the change: temporarily put back `only_tool_uses &&` in front of the `joins` condition, run the same command, and expect all three new tests to FAIL. Remove the temporary line again and confirm PASS. Do not commit the temporary line.

- [ ] **Step 3: Update the README sentence**

Replace the sentence that starts "When `after_message = i` falls inside one model response" with:

"When `after_message = i` falls inside one model response, the marked prefix can also hold that response's later `tool_use` blocks, because the blocks of one response keep the response order. It can also hold the blocks of a later assistant message that joined an open tool round (a round whose results are not all in the history before that message)."

Run: `npx markdownlint-cli2 crates/paigasus-helikon-providers-anthropic/README.md`
Expected: `Linting: 1 file(s)` and `0 error(s)`.

- [ ] **Step 4: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/translate/request.rs crates/paigasus-helikon-providers-anthropic/README.md
git commit -m "test(providers): SMA-836 pin thinking and rollback behavior of a joined anthropic message"
```

### Task 3: Bedrock translator joins text and mixed messages

**Files:**
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/request.rs` (`translate_pass`, `AssistantMessage` arm about lines 500-522; tests about 1782-1805)
- Modify: `crates/paigasus-helikon-providers-bedrock/src/translate/replay_tests.rs` (label in `main_histories` about line 231; `sma824_shapes_keep_reasoning_beside_their_tool_use` about 595-620; one new test)

**Interfaces:**
- Consumes: nothing from Tasks 1-2. Helpers in `request.rs` tests: `user(Vec<ContentPart>)`, `assistant(Vec<ContentPart>)`, `text`, `tool_use_item(id) -> ContentPart`, `call_item(id) -> Item`, `res(id)`, `tu`, `tr`, `tx`, `msg(role, Vec<Value>)`, `wire(&[Item]) -> Result<Value, ModelError>`. In `replay_tests.rs`: `block(index, sig)`, `text_pos(index, bytes)`, `tool_pos`, `tool_use_part`, `res`, `rs(sig)`, `replay(&[Item]) -> Result<Value, String>`.

- [ ] **Step 1: Write the failing tests**

In `request.rs`, rename `assistant_message_flushes_calls_before_results` to `text_assistant_inside_open_round_joins_it`; same items; expected:

```rust
json!([
    msg("user", vec![tx("q")]),
    msg("assistant", vec![tx("a"), tu("t1"), tu("t2"), tu("t3"), tx("b")]),
    msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
])
```

Add:

```rust
#[test]
fn mixed_assistant_inside_open_round_matches_top_level_form() {
    let head = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
        res("t1"),
    ];
    let tail = vec![res("t2"), res("t3")];
    let mut nested_form = head.clone();
    nested_form.push(assistant(vec![text("b"), tool_use_item("t3")]));
    nested_form.extend(tail.clone());
    let mut top_level = head;
    top_level.push(assistant(vec![text("b")]));
    top_level.push(call_item("t3"));
    top_level.extend(tail);
    let expected = json!([
        msg("user", vec![tx("q")]),
        msg("assistant", vec![tu("t1"), tu("t2"), tx("b"), tu("t3")]),
        msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
    ]);
    assert_eq!(wire(&nested_form).unwrap()["messages"], expected);
    assert_eq!(wire(&top_level).unwrap()["messages"], expected);
}

#[test]
fn text_inside_open_round_then_blank_user() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_item("t1"), tool_use_item("t2")]),
        res("t1"),
        assistant(vec![text("b")]),
        user(vec![text("")]),
    ];
    assert_eq!(
        wire(&items).unwrap()["messages"],
        json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tu("t1"), tu("t2"), tx("b")]),
            msg("user", vec![tr("t1")]),
        ])
    );
}
```

In `replay_tests.rs`: in `sma824_shapes_keep_reasoning_beside_their_tool_use`, rename the variable `flushes` to `text_joins`, change its comment to say that `b` now joins the open round, and change its expected array to

```rust
json!([
    msg("user", vec![tx("q")]),
    msg("assistant", vec![rs("SIG_FAKE_1"), tx("a"), tu("t1"), tu("t2"), tu("t3"), tx("b")]),
    msg("user", vec![tr("t1"), tr("t2"), tr("t3")]),
])
```

In `main_histories`, the label comment becomes `// text_assistant_inside_open_round_joins_it`. Add:

```rust
#[test]
fn joined_text_keeps_its_reasoning_block() {
    let items = vec![
        user(vec![text("q")]),
        assistant(vec![tool_use_part("t1"), tool_use_part("t2")]),
        res("t1"),
        assistant(vec![block(0, "SIG_FAKE_1"), text("b"), text_pos(1, 1)]),
        res("t2"),
    ];
    assert_eq!(
        replay(&items).unwrap(),
        json!([
            msg("user", vec![tx("q")]),
            msg("assistant", vec![tu("t1"), tu("t2"), rs("SIG_FAKE_1"), tx("b")]),
            msg("user", vec![tr("t1"), tr("t2")]),
        ])
    );
}
```

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-bedrock --lib translate`
Expected: FAIL for the four changed or new open-round tests (`text_assistant_inside_open_round_joins_it`, `mixed_assistant_inside_open_round_matches_top_level_form`, `text_inside_open_round_then_blank_user` returns the "would end with an assistant message" error, `joined_text_keeps_its_reasoning_block`) and for `sma824_shapes_keep_reasoning_beside_their_tool_use`. Other tests PASS.

- [ ] **Step 3: Implement the join**

In the `AssistantMessage` arm of `translate_pass`, remove `blocks.iter().all(|b| b.is_tool_use() || b.is_reasoning())` from the join condition. On the join path, before `pending_assistant.extend(blocks)`, add a `tracing::debug!` with `target: "paigasus::bedrock::translate"`, fields `item = i` and `blocks = blocks.len()` (use the loop's item index variable), and the message "assistant message inside an open tool round joins that round".

Rewrite the arm comment: any non-empty message inside an open round (results pending, not all calls answered) joins that round, as a call does: the nested form of `Item::ToolCall`, and a message with text (SMA-824, SMA-836). The join runs only where a flush would put a user turn that lacks a result right after the open assistant turn; Converse rejects that turn (SMA-836 probe), so no accepted request changes. Do **not** copy the Anthropic invariants: here `pending_assistant` can hold queued calls on the join path. Do not add a `debug_assert!` about it.

- [ ] **Step 4: Run the crate tests**

Run: `cargo test -p paigasus-helikon-providers-bedrock --all-features`
Expected: PASS, no `.snap.new` files.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-providers-bedrock/src/translate/request.rs crates/paigasus-helikon-providers-bedrock/src/translate/replay_tests.rs
git commit -m "fix(providers): SMA-836 let text and mixed messages join an open bedrock round"
```

### Task 4: Live tests

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/tests/live.rs` (after `nested_tool_use_inside_open_round_is_accepted`)
- Modify: `crates/paigasus-helikon-providers-bedrock/tests/live.rs` (after `whitespace_assistant_before_tool_round_keeps_order`; module doc run section)

**Interfaces:**
- Anthropic helpers: `skip_if_no_key()`, `user`, `assistant`, `result`, `nested(&[&str])`, `run_accepted(messages, with_tool: bool, last_turn_cache: bool)`. Add `fn mixed(text: &str, id: &str) -> Item` (an `AssistantMessage` with `[Text, ToolUse { name: "ping", args: {} }]`, `agent: None`).
- Bedrock helpers: `skip_if_missing_env() -> Option<String>`, `user`, `assistant`, `tool_result(id, text)`, `ping_tool()`, `send_and_assert_ok(model_id, messages, tools)`. Add a local `fn open_round_history(middle: Item) -> Vec<Item>` that builds `user("Ping three hosts."), AssistantMessage[ToolUse a, ToolUse b], tool_result(a, "pong"), middle, tool_result(b, "pong"), ...` as below.

- [ ] **Step 1: Write the tests** (all `#[tokio::test] #[ignore]`)

Anthropic, ids `toolu_01A09q90qw90lq917835lq9`, `toolu_01B09q90qw90lq917835lq8`, `toolu_01C09q90qw90lq917835lq7` as `(a, b, c)`:
- `mixed_assistant_inside_open_round_is_accepted`: `user("ping three times"), nested(&[a, b]), result(a), mixed("One more.", c), result(b), result(c), assistant("done"), user("reply ok")`; `run_accepted(msgs, true, false)`.
- `text_only_assistant_inside_open_round_is_accepted`: `user("ping two hosts"), nested(&[a, b]), result(a), assistant("Waiting for the second host."), result(b), assistant("done"), user("reply ok")`; `run_accepted(msgs, true, false)`.

Bedrock, ids `tu_1`, `tu_2`, `tu_3`:
- `mixed_assistant_inside_open_round_is_accepted`: `[tu_1, tu_2]`, result `tu_1`, `AssistantMessage[Text "One more.", ToolUse tu_3]`, results `tu_2`, `tu_3`, `assistant("done")`, `user("Reply ok.")`; `send_and_assert_ok(&model_id, msgs, vec![ping_tool()])`.
- `text_only_assistant_inside_open_round_is_accepted`: the same with `assistant("Waiting for the second host.")` as the middle item and no `tu_3`.

Add a run section to the Bedrock module doc ("## Open tool round with text (SMA-836)") with the two commands below.

- [ ] **Step 2: Compile**

Run: `cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock --test live --no-run`
Expected: builds with no warnings.

- [ ] **Step 3: Run live (controller step, needs credentials)**

The controller runs these, not the implementer subagent:

```sh
AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 BEDROCK_MODEL_ID=us.anthropic.claude-sonnet-4-6 \
  cargo test -p paigasus-helikon-providers-bedrock --test live inside_open_round -- --ignored --nocapture
AWS_PROFILE=maip-dev-admin AWS_DEFAULT_REGION=us-east-1 BEDROCK_MODEL_ID=us.amazon.nova-lite-v1:0 \
  cargo test -p paigasus-helikon-providers-bedrock --test live inside_open_round -- --ignored --nocapture
```

Expected: `2 passed` for each model. The Anthropic pair needs `ANTHROPIC_API_KEY` in the environment, which Sven provides (`cargo test -p paigasus-helikon-providers-anthropic --test live inside_open_round -- --ignored --nocapture`); expected `3 passed` (the SMA-834 test matches the filter too). Record the output for the PR body.

- [ ] **Step 4: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/tests/live.rs crates/paigasus-helikon-providers-bedrock/tests/live.rs
git commit -m "test(providers): SMA-836 add live tests for text inside an open tool round"
```

### Task 5: Full gates and memory (controller)

- [ ] **Step 1: Run the CI gates that this change touches**

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
npx markdownlint-cli2 docs/superpowers/specs/2026-12-20-sma-836-open-round-text-design.md docs/superpowers/plans/2026-12-20-sma-836-open-round-text.md crates/paigasus-helikon-providers-anthropic/README.md
bash scripts/check-book-sync.sh
```

Expected: every command exits 0. `cargo test` includes `tests/workspace-lints` (the tracing `target:` lint).

- [ ] **Step 2: Replace the stale Brain memories**

Retract the memories that call SMA-836 a known gap (`entire brain recall "SMA-836 known gap" --json`, then `entire brain memories retract <id>` for each), and record the new rule:

```sh
entire brain remember "Since SMA-836 the Anthropic and Bedrock translators let any non-empty assistant message (text, mixed or tool-use-only) join an open tool round; the join runs only where the old flush gave a user turn without a result, which both APIs reject (probe 2026-12-20, 8 models). Thinking cost under drop_block is tracked in SMA-978; ParallelAgent interleaving in SMA-979." --path architecture.data.flow --json
```
