# SMA-978 joined-thinking comments: implementation plan

Spec: `docs/superpowers/specs/2026-12-21-sma-978-joined-thinking-design.md`.
Execution: inline (Sven, Gate 1). Comments only; no logic or test change.

## Task 1: Anthropic comments

File: `crates/paigasus-helikon-providers-anthropic/src/translate/request.rs`.

1. In the doc of `translate_messages`, replace
   "(SMA-834, SMA-836); SMA-978 tracks the cost of this under `drop_block`."
   with "(SMA-834, SMA-836).", then add: "Under `drop_block`, a model with the
   prefix check drops the thinking block of a joined item
   (`prefix_binding_mismatch`), because the response that made it had a
   different prefix. It keeps the thinking blocks of later responses made on
   the joined history (SMA-978 probe, `claude-sonnet-5-5`, one run). The
   translator keeps the block on purpose: a drop here loses the same block,
   and a model without the check can still use it."
2. In the `AssistantMessage` join-arm comment, replace "With `drop_block`
   this can cost the reasoning after the join point (SMA-978)." with a short
   form of the same three facts.

## Task 2: Bedrock comment

File: `crates/paigasus-helikon-providers-bedrock/src/translate/request.rs`.

Replace "With `drop_block` this can cost the reasoning after the join point
(SMA-978)." with: on the Anthropic API, `drop_block` drops only that block
and keeps the reasoning of later responses made on the joined history
(SMA-978 probe); the SMA-846 probe saw no prefix check on Bedrock (it checked
the signature, not the order); the block stays on purpose.

## Task 3: Verify

```bash
rg -n "SMA-978 tracks|cost the reasoning|after the join point" crates/   # no output
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-anthropic -p paigasus-helikon-providers-bedrock
cargo test -p paigasus-helikon-workspace-lints
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
```

Commit: `docs(providers): SMA-978 record the drop_block probe for a joined thinking block`.

Brain changes run after the merge (coordinator ruling), not in this PR.
