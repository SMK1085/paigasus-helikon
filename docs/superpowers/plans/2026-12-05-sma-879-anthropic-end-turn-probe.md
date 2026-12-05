# SMA-879 Anthropic end_turn probe comment Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Record in `stream.rs` that the probed Anthropic API ends every tool call with `tool_use`, so `end_turn` stays `Stop`.

**Architecture:** One comment at the `"end_turn" | "stop_sequence"` arm of `MessageTranslator::finish_or_error`. No code or test change.

**Tech Stack:** Rust, `paigasus-helikon-providers-anthropic`.

**Spec:** `docs/superpowers/specs/2026-12-05-sma-879-anthropic-end-turn-probe-design.md`

## Global Constraints

- No behaviour change: no new code, no new test, no `tracing` call (Gate 1, spec §8).
- The comment names tickets and the probe script path, not the spec path (spec §4).
- Comment text is in ASD-STE100 Simplified Technical English (house rule).
- Commit type `docs`, scope `providers-anthropic` (`.versionrc` allowlist).

## Review Focus

None. The change has no runtime behaviour. The risk is a wrong claim in the
comment; the reviewer checks each claim against the spec §4 bullets and the
code it names.

---

### Task 1: The probe comment

**Files:**
- Modify: `crates/paigasus-helikon-providers-anthropic/src/stream.rs` (the
  `"end_turn" | "stop_sequence"` arm of `finish_or_error`, about line 490)

**Interfaces:** none.

- [ ] **Step 1: Add the comment directly above the `"end_turn" | "stop_sequence" =>` arm**

Exact copy:

```rust
            // `end_turn` after a tool block stays `Stop` here. Bedrock reports
            // `ToolCalls` for it (SMA-878), but the Anthropic API does not send
            // it: a probe on 2026-12-05 (SMA-879) got `tool_use` after 42 of 42
            // tool blocks. It covered claude-haiku-5-5, claude-sonnet-4-6 and
            // claude-haiku-4-5 with forced, `any` and `auto` tool choice, and
            // claude-sonnet-5-5 and claude-opus-5-5 with `auto` (they reject
            // the other two, SMA-848). The probe did not cover proxies or other
            // endpoints that use this format. Script:
            // docs/superpowers/probes/2026-12-05-sma-879-anthropic-end-turn-probe.sh
            //
            // If the API does send `end_turn` after a tool block:
            // - Outside synthesis, a named tool call still runs, because the
            //   core decides by the items. The safety net in `terminal_events`
            //   does not run, so an unclosed block with no input delta is
            //   dropped with no message.
            // - In synthesis that `LlmAgent` drives, the request declares no
            //   real tools, so no real tool block can occur.
            // - In synthesis with a caller-set `response_format` and real
            //   tools, the real call goes to the core with `Stop` and runs.
            //   Under `tool_use` it gives the error below.
            // Probe again for a new model family, for the SMA-848 fix, or for
            // proxy support. If a capture shows the shape, copy the SMA-878
            // rule. `stop_sequence` stays `Stop`: it can cut a tool input.
```

- [ ] **Step 2: Run the crate gates**

Run: `cargo fmt --all -- --check && cargo clippy -p paigasus-helikon-providers-anthropic --all-features --all-targets -- -D warnings && cargo test -p paigasus-helikon-providers-anthropic --all-features`
Expected: no fmt diff, no clippy warning, all tests pass (live tests skip with no key).

- [ ] **Step 3: Commit**

```bash
git add crates/paigasus-helikon-providers-anthropic/src/stream.rs
git commit -m "docs(providers-anthropic): SMA-879 record the end_turn probe in finish_or_error"
```
