# SMA-978: the thinking block of a joined item under `drop_block`

Linear: [SMA-978](https://linear.app/smaschek/issue/SMA-978/thinking-blocks-of-an-item-that-joins-an-open-tool-round-may-fail-the)

## Intent

An assistant message inside an open tool round joins that round (SMA-834 for
tool-use-only messages, SMA-836 / PR #507 for text and mixed messages). The
Anthropic and Bedrock translators keep the thinking or reasoning block `T` of
the joined message, for example `[T0, t1, t2, T, b, t3]`.

With `ExtendedThinking::Adaptive` the provider sends `drop_block`. The SMA-840
spec says that the API then drops the first block whose prefix changed and
every later thinking block. The SMA-836 spec gave this as a possible cost: the
model can lose its reasoning from the join point on, with no error. No probe
had measured it. This ticket measures it and decides the rule.

## Probe (2026-12-21)

Script: `docs/superpowers/probes/2026-12-21-sma-978-joined-thinking-probe.py`.
Anthropic Messages API, `claude-sonnet-5-5`, the body that the crate sends for
`Adaptive` (`drop_block`, the beta `thinking-binding-controls-2026-08-01`,
effort `max`), one run, run by Sven. The script counts the `thinking_dropped`
entries in `input_transformations`.

Shapes, after `user q`. `R1 = [T0, t1, t2]`. `R2 = [T, b, t3]` is a later
response with a signed thinking block `T`.

- `natural`: `asst R1, user[r1, r2, text], asst R2, user[r3]`. Each block is
  at its own position.
- `joined_keep`: `asst[R1 + R2], user[r1, r2, r3, text]`. This is the
  translator output today.
- `joined_drop`: as `joined_keep`, but without `T`.
- `*_next`: the shape above, then the answer `R3` with its own thinking block
  `T3`, then one more user text.

Sources of `R2`:

- `after_result`: the second turn of the same conversation, after the results
  of `R1` (the SMA-834 / SMA-836 assumption).
- `foreign`: the first turn of a different conversation (the `ParallelAgent`
  path).

| Source | Shape | HTTP | `thinking_dropped` | Path |
|---|---|---|---|---|
| `after_result` | `natural` | 200 | 0 | - |
| `after_result` | `joined_keep` | 200 | 1 | `messages.1.content.4` |
| `after_result` | `joined_keep_next` | 200 | 1 | `messages.1.content.4` |
| `after_result` | `joined_drop` | 200 | 0 | - |
| `after_result` | `joined_drop_next` | 200 | 0 | - |
| `foreign` | `joined_keep` | 200 | 1 | `messages.1.content.4` |
| `foreign` | `joined_keep_next` | 200 | 1 | `messages.1.content.4` |
| `foreign` | `joined_drop` | 200 | 0 | - |
| `foreign` | `joined_drop_next` | 200 | 0 | - |

The reason of each drop is `prefix_binding_mismatch`.

The path `messages.1.content.4` is the position of `T`. The probe logs no
block types, so this is an inference: `joined_drop` has 0 drops, so the
dropped block is in `R2`, and a single drop means one block. `R1` had one
more block than the diagram shows, most likely a text block.

What the probe shows:

1. In the joined turn, the API drops `T`, the block at the join point. `T0`
   before it stays. The request succeeds.
2. `T3` was made on the joined history itself, so its own prefix did not
   change. The drop of `T` did not spread to `T3`: each `_next` request has
   exactly one drop, at the path of `T`.
3. The result is the same for both sources of `R2`.
4. Option B (drop `T` in the translator) gives 0 drops. It loses the same
   block `T`. On a model with the prefix check, keeping `T` caused no
   additional thinking block to be dropped in the measured requests. The
   token and caching costs of keeping `T` are not measured (see "Decision").

What the probe does not show:

- **A later block made on a different view of the history.** On the
  `ParallelAgent` path (the only SDK writer of the joined shape that SMA-836
  found), each branch ran on its own view. A later run reads the merged log.
  The translator ignores `agent` and sends the thinking blocks of every
  branch. A branch block made after the first interleave was signed against
  the view of its branch. So, by the same rule, it can fail the check by
  itself, and the reasoning from the join point on can be lost there. Option
  B loses it too. This is an inference from a code read, not a probe result.
  SMA-979 fixes the order in the recorder.
- **The SMA-840 sentence "and every later thinking block".** It came from the
  API reference and was not probed. This probe did not test a change of the
  history before existing blocks, so it neither confirms nor refutes that
  sentence.
- **The chain to the previous thinking block** (SMA-840 spec, "Facts"). `T`
  was already dropped when the API made `T3`, so the probe does not show
  what `T3` chains to.

Other limits: one run, one model, the Anthropic API only. All requests had no
`system` and the same tools; real branches often differ. The script measured
`natural` without a `_next` request, so it shows that `T` is valid at its own
position, but nothing about a later block there. No positive control for a
spread (a block made on the natural history, then moved). No `usage` record,
so the token cost is not measured. No `redacted_thinking` block. On Bedrock,
the SMA-846 probe saw no prefix check (Bedrock checked the signature but not
the block order), so Bedrock is not measured.

## Decision

Sven, 2026-12-21: **keep `T`** (option 1 of SMA-836, option A of this
ticket). The translators do not change. The reasons:

- On a model with the prefix check, the API drops only `T` here. Option B
  loses the same block and changes the SMA-834 and SMA-824 outputs.
- On a model or account without the check (for example `claude-haiku-4-5`
  with `Enabled`), option A sends `T`, and the model can use it. This is an
  expectation: no probe shows that the model uses `T`.
- The cost is the input tokens of the dropped block on each later request of
  the session, because `T` stays in the history, and no error. The token
  count and the effect on prompt caching are not measured.

## Goals

Only comments, docs and the record of the probe change.

1. **Anthropic** (`crates/paigasus-helikon-providers-anthropic/src/translate/request.rs`):
   - The doc of `translate_messages`: replace "SMA-978 tracks the cost of
     this under `drop_block`." with the probe result and the reason to keep
     the block. Draft: "Under `drop_block`, a model with the prefix check
     drops the thinking block of a joined item (`prefix_binding_mismatch`),
     because the response that made it had a different prefix. It keeps the
     thinking blocks of later responses made on the joined history (SMA-978
     probe, `claude-sonnet-5-5`, one run). The translator keeps the block on
     purpose: dropping it here loses the same block, and a model without the
     check can still use it."
   - The comment of the `AssistantMessage` join arm: replace "With
     `drop_block` this can cost the reasoning after the join point
     (SMA-978)." with a short form of the same text, including the reason to
     keep the block.
2. **Bedrock** (`crates/paigasus-helikon-providers-bedrock/src/translate/request.rs`,
   the comment of the `AssistantMessage` join arm): replace the same
   sentence. Say that the probe ran on the Anthropic API, where the API drops
   only the joined block and keeps the blocks of later responses made on the
   joined history. Say that the SMA-846 probe saw no prefix check on Bedrock
   (it checked the signature, not the order). Give the reason to keep the
   block.
3. **The probe script** stays committed in `docs/superpowers/probes/`. It
   gets one small change: it prints the block types of `R1` and `R2` (types
   only), so a later run shows the path of `T` directly. The script is not
   run again for this ticket.
4. **Brain.** Retract the memory that calls the cost "a cost no probe has
   measured" (`fact:b13ff695af4dffec5d04fc57`). Update or replace the two
   memories that say the cost "is tracked in SMA-978"
   (`fact:a7c9b2b581955a3c4fd4a746`, and `fact:0ed640c179b8ab8d9839c9d9` if
   it says the same). Add one memory with the probe result in the scope
   above and the decision.

## Non-goals

- No change to the translator logic or to any test.
- No edit of the SMA-836 spec. It is a historical record.
- No README or mdBook change. The README cache note (`after_message`) is
  about cache prefixes, not about the thinking cost, and no public doc
  mentions the joined-item cost. The public API does not change.
- No change to the SMA-840 text "the API drops that block and every later
  thinking block" (`settings.rs` of both crates, the Anthropic `lib.rs` and
  README, the mdBook `model-providers.md`). That text describes a change of
  the history before blocks that already exist, for example a changed
  `system`. It is correct for blocks made before the change, and it says
  nothing about blocks made after it. This probe did not test that case. The
  text can overstate the cost, which is the safe direction.
- No new live test. The probe script records the API fact, and the
  translator does not depend on it.
- No Bedrock probe.
- No debug log of `input_transformations` in the stream parser. A host cannot
  see a drop today. This is a follow-up candidate, not part of this ticket.

## Tests

The comments change only. The gates: `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-features --all-targets -- -D warnings`,
`cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock`,
`cargo test -p paigasus-helikon-workspace-lints`, and
`RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`.

A check that the old text is gone:
`rg -n "SMA-978 tracks|cost the reasoning|after the join point" crates/`
returns nothing.

## Release

Commit type `docs(providers)` (`providers` is in the `.versionrc` allowlist).
The change touches files in both provider crates, so release-plz gives each
a patch bump. The bump cascades to their dependents: the facade,
`paigasus-helikon-cli` and `paigasus-helikon-runtime-agentcore`. No hand bump.

## Changelog (spec challenge, 2026-12-21)

Verdict: APPROVE WITH CHANGES.

Folded in:

- MAJOR, the "one block" cost was stated too widely: finding 2 now says that
  `T3` was made on the joined history. A new list gives what the probe does
  not show (the `ParallelAgent` views, the SMA-840 sentence, the chain). The
  comment drafts carry the same scope.
- MINOR: the path `content.4` is explained; the limits are corrected and
  completed; the token cost and the Haiku reason are marked as not measured;
  the comments say why `T` is kept; the Bedrock comment cites the SMA-846
  signature-only finding; the non-goal on the public text is made consistent
  and the open point is closed; the release cascade lists cli and
  runtime-agentcore; all Brain memories that cite SMA-978 are listed; a
  check for the old text is added.
- QUESTION, a debug log of `input_transformations`: listed as a non-goal and
  a follow-up candidate.

Not acted on:

- QUESTION, overlap with SMA-979: SMA-979 changes the recorder in core, not
  the translator comments. The new comments do not point to SMA-979, because
  the translator keeps the join for old logs after SMA-979 too.
- QUESTION, what the API reference says about the chain: not answered. The
  spec no longer claims that the SMA-840 sentence is false, so the decision
  does not depend on it.
