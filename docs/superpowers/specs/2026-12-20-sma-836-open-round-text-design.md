# SMA-836: Anthropic and Bedrock translators keep an open tool round whole at a text or mixed assistant message

Linear: [SMA-836](https://linear.app/smaschek/issue/SMA-836/anthropic-and-bedrock-translators-split-an-open-tool-round-at-a-text)

## Intent

A tool round is open when results are pending and not all calls of the last
assistant turn have a result. SMA-834 (Anthropic, PR #368) and SMA-824
(Bedrock, PR #365) let an assistant message of only tool uses (and thinking or
reasoning blocks) join an open round. An assistant message with text still
flushes the pending results. The user turn after the open assistant turn then
lacks a result, and the API rejects the request.

Both forms of the core model give the same rejected request:

- Nested: `AssistantMessage[Text b, ToolUse t3]`.
- Top-level: `AssistantMessage[Text b]`, then `ToolCall t3`. `build_items`
  emits this form for a response with text and calls.

Example items: `user q, assistant[t1, t2], ToolResult t1, assistant[text b,
tool use t3], ToolResult t2, ToolResult t3`.

- Today: `user[q], assistant[t1, t2], user[r1], assistant[b, t3], user[r2, r3]`.
  Rejected.
- With the fix: `user[q], assistant[t1, t2, b, t3], user[r1, r2, r3]`.

## Probe results (2026-12-20)

Script: `docs/superpowers/probes/2026-12-20-sma-836-open-round-text-probe.py`.
Each request has one `ping` tool and `maxTokens: 64`. Bedrock Converse,
`us-east-1`, profile `maip-dev-admin`.

| Shape | Assistant / user turns after `user q` |
|---|---|
| `today_mixed` | `[t1, t2]`, `[r1]`, `[b, t3]`, `[r2, r3]` |
| `today_text_only` | `[t1, t2]`, `[r1]`, `[b]`, `[r2]` |
| `join_mixed` | `[t1, t2, b, t3]`, `[r1, r2, r3]` |
| `join_text_only` | `[t1, t2, b]`, `[r1, r2]` |
| `text_first` | `[b, t1, t2, t3]`, `[r1, r2, r3]` |

| Model (Bedrock) | `today_*` | `join_mixed` | `join_text_only` | `text_first` |
|---|---|---|---|---|
| `us.anthropic.claude-sonnet-4-6` | rejected | accepted | accepted | accepted |
| `us.anthropic.claude-sonnet-5-5` | rejected | accepted | accepted | accepted |
| `us.anthropic.claude-haiku-4-5-20251001-v1:0` | rejected | accepted | accepted | accepted |
| `us.amazon.nova-lite-v1:0` | rejected | accepted | accepted | accepted |
| `us.amazon.nova-pro-v1:0` | rejected | accepted | accepted | accepted |

The rejection is `ValidationException: Expected toolResult blocks at
messages.2.content for the following Ids: <t2>`. This confirms the open
question of the ticket for Bedrock: Converse rejects today's shape.

Anthropic Messages API (same script, argument `anthropic`, run by Sven):

| Model (Anthropic API) | `today_*` | `join_mixed` | `join_text_only` | `text_first` |
|---|---|---|---|---|
| `claude-sonnet-4-6` | rejected | accepted | accepted | accepted |
| `claude-sonnet-5-5` | rejected | accepted | accepted | accepted |
| `claude-haiku-4-5` | rejected | accepted | accepted | accepted |

The rejection is HTTP 400 `messages.3: tool_use ids were found without
tool_result blocks immediately after: <t2>`. The ticket did not name a live
check for the Anthropic API; this probe gives one.

## Goals

1. **Anthropic** (`crates/paigasus-helikon-providers-anthropic/src/translate/request.rs`,
   `Translator::step`, `AssistantMessage` arm). A non-empty message joins the
   open round when both conditions are true:
   1. `pending_tool_results` is not empty,
   2. `round_is_answered(&self.messages, &self.pending_tool_results)` is
      `false`.

   The condition `only_tool_uses` goes away. "Non-empty" means the output of
   `assistant_blocks` (after the thinking drop of a rollback) has at least
   one block, as today. The join path is the one from SMA-834:
   `push_tool_uses` appends the blocks to the last assistant message, and
   `source.wire` gets the target. The name `push_tool_uses` stays wrong for
   text blocks, so it becomes `push_to_open_turn` (private helper, one
   rename).
2. **Bedrock** (`crates/paigasus-helikon-providers-bedrock/src/translate/request.rs`,
   `translate_pass`, `AssistantMessage` arm). The same change: the condition
   `blocks.iter().all(|b| b.is_tool_use() || b.is_reasoning())` goes away.
   The join path stays `pending_assistant.extend(blocks)`.
3. **Parity.** The top-level form needs no own change. `AssistantMessage(text
   b)` joins by goal 1 or 2. The `ToolCall t3` after it sees the same open
   round and joins too, so both forms give the same request.
4. **Code comments.** The Anthropic arm comment says that any non-empty
   message joins an open round, and keeps the two SMA-834 invariants: on the
   join path the last message is an assistant message, and `pending_tool_use`
   is empty. The Bedrock arm comment says the same rule but does **not** copy
   these invariants. Bedrock joins into `pending_assistant`, which can already
   hold queued calls (`t3` in the renamed test below). No
   `debug_assert!(pending_assistant.is_empty())` is added. Both comments give
   the short form of the anti-goal argument below.
5. **Stale words.** Comments and docs that describe the old behavior change in
   the same PR: the Anthropic test comments that say both forms "must flush"
   (`request.rs`, the doc and body of
   `mixed_assistant_inside_open_round_matches_top_level_form`), the docs of
   `tool_use_target` and `push_tool_uses` ("tool_use blocks"), the Bedrock
   label `assistant_message_flushes_calls_before_results` in the shape list of
   `replay_tests.rs`, and the comment and variable `flushes` in
   `sma824_shapes_keep_reasoning_beside_their_tool_use`.
6. **Debug log.** The `AssistantMessage` join path of each crate writes one
   `tracing::debug!` with a `target:` (`paigasus::anthropic::translate`,
   `paigasus::bedrock::translate`), as the workspace lint requires. It logs
   the item index and the block count, never text. The `AssistantMessage`
   join path runs only for a history that is rejected today, so the line does
   not fire on valid histories. (A `ToolCall` that folds into the last
   assistant message goes through its own arm and does not log.)
7. **README cache note** (`crates/paigasus-helikon-providers-anthropic/README.md`,
   the sentence after the `CacheHint` table). It says the prefix "can also
   hold that response's later `tool_use` blocks". After this change the prefix
   can also hold blocks of a later response that joined an open round. The
   sentence changes to say that.

## Why this is safe (anti-goal argument)

The join path changes no request that the API accepts today. The reason:

1. Today, on the non-join path, `flush_pending_user` (Anthropic) or
   `flush_user_results` (Bedrock) pushes exactly the pending results as the
   next message after the trailing assistant run.
2. `round_is_answered == false` means that a call of that run has no result
   in that user message.
3. An assistant message comes next, so the API cannot merge that user message
   with a later one.
4. So today's request has a user turn that lacks a result right after the
   open assistant turn. Both APIs reject it, on all eight models probed.

The decision does not change under the Anthropic rollback, because a
tentative message holds no `tool_use` block. It does not change under the
Bedrock strip loop, because a strip removes only reasoning blocks, and a
reasoning-only item joined already before this change.

## Assumption

An assistant message inside an open round belongs to the same model response,
or to a response that came before the last results. SMA-834 made this
assumption for tool-use-only messages (and the `ToolCall` arm made it before).
This spec accepts it for text too. If the text is really a reaction to `r1`
from a later response, the model sees that text before `r1` in the joined
turn. That is a different order, but the request is valid, and today it is
rejected.

## Which SDK paths write this shape

A code read on 2026-12-20 (not a run) found these:

- **`ParallelAgent`** (`crates/paigasus-helikon-core/src/workflow.rs`) merges
  the event streams of its branches. The session recorder
  (`session.rs`, `SessionRecorder::observe`) appends the events in arrival
  order. So branch A can record `ToolCalled a1, a2`, `ToolReturned a1`, then
  an assistant message or call of branch B, then `ToolReturned a2`. The
  stored log, and the history that a later run reads from it, then has this
  shape.
- **Cancel or timeout** under `ParallelAgent` (`session.rs`, `drain`): the
  synthetic cancel result of an unanswered call goes to the end of the log,
  after the events of the other branches.
- Not found: a single-agent tool batch, deferred calls (the resume results go
  first), handoffs (SMA-810 repairs the old layout), agent-as-tool (own
  session), compaction, and the sqlite and postgres backends.

For the `ParallelAgent` path the assumption above is false: the joined text
comes from a different agent. Approach A then puts the text of branch B into
the turn of branch A. The request is valid, but the order mixes two agents.
Approach C (move the late results up) would keep the two branches apart for
this path. Decision (Sven, Gate 1, 2026-12-20): keep approach A in the translators,
because it repairs every history that is rejected today. The follow-up
[SMA-979](https://linear.app/smaschek/issue/SMA-979) fixes the order in the
recorder, at the source.

## Invariants that stay true

- **`last_item_dropped`** (Anthropic) and **`last_user_dropped`** (Bedrock):
  on the join step a `ToolResult` came after any dropped user message, so the
  flag is already `false`. The join sets it to `false` again, for symmetry.
- **Thinking-only messages** (Anthropic). Today they join already
  (`only_tool_uses` is `true` for a thinking-only message). No change. The
  rollback save stays `(thinking_only && !joins)`.
- **Rollback path** (Anthropic). Text can now join a tentative thinking-only
  message. `restore` stays correct, because a join adds blocks only to the
  last message. A test pins this (below).
- **`prefix_ends`** (Anthropic cache hints). It is a running maximum in wire
  order, so a block of a later item in an earlier message changes nothing.
- **Bedrock `current` source.** A joined text message with no source sets
  `current = None`, as a flushed one does today. No change.

## Changed error on the blank-user path

Example: `user q, nested[t1, t2], r1, asst("b"), user("")`.

- Today the text message flushes `r1`. The blank user message then sets
  `trailing_message_dropped` (Anthropic) or `last_user_dropped` (Bedrock), and
  the caller gets a local error (Bedrock) or the trailing-message handling
  (Anthropic).
- With the join, `r1` stays pending and goes into the user turn. The request
  goes out, and the API rejects it because `t2` has no result.

Both outcomes are failures, so the anti-goal holds. Only the type of the
error changes. One test in each crate pins the new output.

## Thinking and reasoning blocks of a joined item

The keep rule keeps the thinking block `T` of a joined message `[thinking T,
text b]`, because its own text block is in the same wire message. The wire
turn is then `[t1, t2, T, b]`. SMA-834 already sends this kind of turn for a
tool-use-only message (`sma834_join_with_thinking_both_forms`), and the API
accepts it (SMA-840 probes, HTTP 200).

Cost: with `Adaptive` thinking the provider sends `drop_block`. Then the API
drops a thinking block whose prefix changed, and every later thinking block
(SMA-840 spec, "prefix check"; README). In the joined turn, `t1` and `t2` come
before `T` in the same message, but the request that produced `T` most likely
had `T` first in a new message after `r1`. The model can then lose its
reasoning from that point, with no error. No probe has measured this.

Options:

1. **Keep `T` (parity with SMA-834).** No new rule. State the cost in both
   arm comments and in the doc of `translate_messages`. A follow-up ticket
   decides the rule for SMA-834 and SMA-836 together, with a probe on
   `claude-sonnet-5-5`, `Adaptive` and `drop_block`.
2. **Drop the thinking and reasoning blocks of any item whose blocks go into
   an existing wire message.** This is consistent with the rule "a thinking
   block must not go into a round that a different response made". It also
   changes the SMA-834 and SMA-824 outputs
   (`sma834_join_with_thinking_both_forms`, the Bedrock `joins` case of
   `sma824_shapes_keep_reasoning_beside_their_tool_use`), so the scope grows.

Decision (Sven, Gate 1, 2026-12-20): option 1. The follow-up is
[SMA-978](https://linear.app/smaschek/issue/SMA-978).

## Non-goals

- `Item::System` and `Item::UserMessage` inside an open round still flush.
  Bedrock has a test for the system case
  (`blank_system_inside_open_round_still_flushes`); Anthropic has none, and
  this change adds none. Their output is rejected today and stays rejected.
- No de-duplication of tool-use ids (as in SMA-834).
- No look-ahead for late results, and no reordering of text inside the turn.
- No change to other providers (OpenAI, LiteLLM, Gemini). Whether they have
  the same gap, and whether the rule moves into one step in core, is a
  question for a follow-up ticket.
- No change to `round_is_answered`, `assistant_blocks`, `user_blocks`, or the
  core crate.

## Approaches

Sven picked A on 2026-12-20, before the spec challenge.

1. **A. Join in item order (chosen).** Remove the "only tool uses" condition.
   The turn keeps the order of the history: `t1, t2, b, t3`. It is the
   smallest change, and the probe accepts it on all eight models.
2. **B. Join with the text before the first call** (`b, t1, t2, t3`). It
   changes the history order and needs new rules for thinking blocks, which
   have a fixed order.
3. **C. Move the late results up**, so the two responses stay apart. It needs
   a look-ahead for results, and it changes the tool-use-only behavior of
   SMA-834 and SMA-824, or the two cases differ. Core already moves late
   handoff transfer results up (SMA-810, `session.rs`), and C is the only
   approach that keeps the signed prefix of the later response. Sven
   confirmed A at Gate 1, after this point was raised.

## Tests

Unit tests in the `tests` module of each `request.rs`, unless stated.

Anthropic:

- `mixed_assistant_inside_open_round_matches_top_level_form`: the pinned array
  changes to `[utext("q"), assistant[tu(t1), tu(t2), text b, tu(t3)],
  user[tr(t1), tr(t2), tr(t3)]]`. The parity assertion stays. The doc comment
  loses the "known gap" text.
- `translate/mod.rs`, `baseline::baseline_nested_open_round`: this insta
  snapshot pins today's rejected body for the same history. It is updated on
  purpose, and the test gets a comment: SMA-836 changed this baseline,
  because the API rejected the old body (probe above). The module doc says
  each baseline body "must not change"; it gets the same exception.
- New `text_only_assistant_inside_open_round_joins_it`: `user q, nested[t1,
  t2], r1, asst("b"), r2` gives `[utext q, assistant[t1, t2, b], user[r1,
  r2]]`.
- New `text_assistant_after_answered_round_starts_new_turn`: `user q,
  nested[t1], r1, asst("b"), user("next")` keeps today's output (`assistant[t1],
  user[r1], assistant[b], user[next]`). This pins the answered-round branch.
- New `text_inside_open_round_then_blank_user`: the blank-user example above.
  It pins the new output and `trailing_message_dropped == false`.
- New, in `thinking_round_trip_tests`:
  - `text_joins_tentative_thinking_message`: `user q, nested[t1, t2],
    asst[reasoning, thinking T_A], r1, asst("b"), r2`. Expected:
    `[utext q, assistant[t1, t2, b], user[r1, r2]]`, and equal to the output
    of `without_anthropic(&items)`.
  - `mixed_join_with_thinking_both_forms`: the accumulator form
    `asst[reasoning, text b, thinking T, text_pos, tool_pos t3]`, then
    `call t3`, and the nested form, inside an open round. Both forms give the
    same pinned output (`T` kept by option 1).
  - `mixed_join_whose_call_lands_after_the_round_drops_thinking`: as above,
    but `r2` closes the round before `call t3`. `T` drops, `b` stays in the
    joined turn, and `t3` goes into a new turn.
- All other existing tests stay green without edits.

Bedrock:

- `assistant_message_flushes_calls_before_results` is renamed to
  `text_assistant_inside_open_round_joins_it` and its expected array changes
  to `[user[q], assistant[a, t1, t2, t3, b], user[r1, r2, r3]]`.
- New `mixed_assistant_inside_open_round_matches_top_level_form`: the same
  parity test as Anthropic, with a pinned array.
- New `text_inside_open_round_then_blank_user`: the blank-user example. It
  pins that the request is now built (no local error).
- `replay_tests.rs`:
  - `sma824_shapes_keep_reasoning_beside_their_tool_use`, the `flushes` case:
    the expected array changes to the joined shape with the reasoning block
    kept. The shared shape list that compares replay with `main` needs only
    the label change.
  - New `joined_text_keeps_its_reasoning_block`: an open round, then
    `assistant[block(0), text b, text_pos(1, 1)]`, then the late results.
    Expected: `[.., tu t2, rs, tx b]` in one assistant turn, with the
    reasoning block kept (through `failing_groups`).

Live tests (`#[ignore]`, as the SMA-834 live test):

- Anthropic `tests/live.rs`: `mixed_assistant_inside_open_round_is_accepted`
  and `text_only_assistant_inside_open_round_is_accepted`, with `run_accepted`.
- Bedrock `tests/live.rs`: the same two, with `send_and_assert_ok`, on one
  Claude model and one Nova model. Bedrock has no SMA-824 open-round live
  test to copy, so these are new.
- No live test with thinking. The probe for the `drop_block` cost belongs to
  the follow-up of option 1.

Run the live tests once before the PR and put the result in the PR body.

## Docs

The public API and the mdBook do not change. The Anthropic README cache note
changes (goal 6). The Brain memories that call SMA-836 a known gap become
stale; the PR replaces them with a memory of the new rule.

## Release

Commit type `fix(providers)`. release-plz gives both provider crates a patch
bump and cascades the facade. No hand bump.

## Open points

- The probe covered Claude and Nova on Bedrock. The Bedrock provider also
  accepts other model families. The join shapes are not probed on them. The
  anti-goal argument still holds for them only if they reject today's shape
  too, which no probe shows.

## Changelog (spec challenge, 2026-12-20)

Verdict: APPROVE WITH CHANGES.

Folded in:

- BLOCKER, Anthropic probe pending: the probe ran (table above).
- MAJOR, `baseline_nested_open_round` snapshot changes: listed in Tests.
- MAJOR, thinking prefix cost: option 1 at Gate 1, follow-up SMA-978.
- MAJOR, no test for the rollback path and the Bedrock strip loop: two tests
  added.
- MINOR: accumulator-form thinking tests, blank-user error change, Bedrock
  invariants not copied, stale words, README cache note, the full anti-goal
  argument, the system test exists only in Bedrock, a debug log on the join
  path.

Rejected:

- MINOR, live tests with thinking: moved to the follow-up of option 1.
