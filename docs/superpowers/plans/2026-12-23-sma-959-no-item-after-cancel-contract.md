# SMA-959 No Item After a Cancel Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The public `Model::invoke` contract says that no stream item comes after a cancel, and `RetryingModel` obeys it.

**Architecture:** Task 1 makes `RetryingModel` obey the rule. Task 2 then states the rule in the core doc, the mdBook and the conformance suite doc.

**Tech Stack:** Rust, `tokio` (`select!`, paused clock), `async-stream`, mdBook.

**Spec:** `docs/superpowers/specs/2026-12-23-sma-959-no-item-after-cancel-contract-design.md`

## Global Constraints

- Work only in the worktree `.claude/worktrees/sma-959-invoke-cancel-doc`. Do not move HEAD, switch branches or push.
- Do not change a crate version, a CHANGELOG, a provider crate or `agent.rs`.
- The inner `invoke` still runs exactly once when the token fired before the first poll.
- Doc text uses ASD-STE100 Simplified Technical English. Copy the spec text verbatim. Only the line wraps can change.
- Commit types: `fix(runtime-tokio)` and `docs(core)`. Each subject starts with `SMA-959` and then a lowercase verb. End each message with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Stage explicit paths. Never use `git add -A`.
- Run cargo in the foreground and wait for its result.

## Review Focus

- The token fired before the first poll, and the inner `invoke` never returns: the stream ends and does not hang (Task 1, test 3).
- The token fired, and the error is retryable but the attempts are exhausted, as with Gemini token auth and `max_attempts(1)`: no item (Task 1, test 1, second case).
- The token fired, and the policy permits a retry of the `invoke` error: no item and no second call (Task 1, test 1, third case).
- No cancel: an `invoke` error still reaches the consumer (existing `quota_exceeded_from_invoke_is_not_retried`).

---

### Task 1: `RetryingModel` yields nothing and ends after a cancel

**Files:**
- Modify: `crates/paigasus-helikon-runtime-tokio/src/retry.rs:179-208` (the inner `invoke` call and its `Err` arm)
- Test: the same file, `mod decorator_tests`

**Interfaces:**
- Consumes: the test helpers `ScriptModel`, `Resp`, `zero_backoff()`, `drain()`.
- Produces: no public API change. New test variant `Resp::InvokePending`: `invoke` counts the call and then never returns.

- [ ] **Step 1: Write the failing tests**

Add `Resp::InvokePending` (also to the `Clone` impl and the stream `match`). In `ScriptModel::invoke`, it does `std::future::pending::<()>().await`. Put the tests after `prefired_cancel_ends_stream_before_backoff`.

```rust
/// Contract pin (SMA-959): an `Err` from the inner `invoke` does not become a
/// stream item after a cancel. Control: `quota_exceeded_from_invoke_is_not_retried`.
#[tokio::test]
async fn prefired_cancel_hides_an_invoke_error() {
    let quota = || ModelError::QuotaExceeded { message: "q".to_owned() };
    for (name, error, policy) in [
        ("not retryable", quota(), zero_backoff()),
        ("attempts exhausted", ModelError::Unavailable, zero_backoff().max_attempts(1)),
        ("retry permitted", ModelError::Unavailable, zero_backoff()),
    ] {
        let model = ScriptModel::new(vec![Resp::InvokeErr(error), Resp::Ok]);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let retrying = RetryingModel::shared(Arc::clone(&model), policy);
        let items = drain(retrying.invoke(ModelRequest::new(), cancel).await.unwrap()).await;
        assert!(items.is_empty(), "{name}: got {items:?}");
        assert_eq!(model.calls(), 1, "{name}");
    }
}
```

`cancel_during_a_pending_invoke_ends_stream` (`start_paused = true`): script `[Resp::InvokePending]`. Spawn `drain(stream)`, sleep 1 ms, assert `model.calls() == 1`, cancel, then await the handle in `tokio::time::timeout(Duration::from_secs(1), handle)`. Assert no timeout, no items and `calls() == 1`.

`prefired_cancel_ends_a_pending_invoke` (`start_paused = true`): the same script, the token fired before the first poll. Drain in the same timeout. Assert no timeout, no items and `calls() == 1`.

- [ ] **Step 2: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-runtime-tokio --all-features --lib retry`
Expected: the three new tests FAIL. The first fails at the case "not retryable". The other two fail with the timeout. All other tests pass.

- [ ] **Step 3: Race the inner `invoke` and check the token**

- Replace the plain await with a `tokio::select!` that is `biased`. The first arm is `inner.invoke(request.clone(), cancel.clone())`. The second arm is `cancel.cancelled()`, which does `return`.
- In the `None` arm of `policy.next_delay`, add `if cancel.is_cancelled() { return; }` before `yield Err(e)`.
- Rewrite the comment "(1)". It says: the `invoke` arm is first, so a token that already fired still lets the inner `invoke` run once and the attempt count stays correct; a pending `invoke` ends the stream when the token fires; no `Err` becomes an item after a cancel (SMA-959).

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-runtime-tokio --all-features`
Expected: PASS.

- [ ] **Step 5: Mutation checks**

Make each change alone, run the Step 2 command, then restore.
- Remove the `is_cancelled` check: `prefired_cancel_hides_an_invoke_error` FAILS.
- Put the `cancelled()` arm first: `prefired_cancel_hides_an_invoke_error` FAILS on `calls()`.

- [ ] **Step 6: Format, lint and commit**

Run: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-runtime-tokio --all-features --all-targets -- -D warnings`

```bash
git add crates/paigasus-helikon-runtime-tokio/src/retry.rs
git commit -m "fix(runtime-tokio): SMA-959 yield no item after a cancel in RetryingModel"
```

---

### Task 2: State the rule in the contract, the book and the suite

**Files:**
- Modify: `crates/paigasus-helikon-core/src/model.rs:64-72`
- Modify: `docs/book/src/concepts/model-providers.md:72-74`
- Modify: `tests/provider-stream-conformance/src/lib.rs:230-238`

**Interfaces:**
- Consumes: the `RetryingModel` behavior from Task 1.
- Produces: doc text only.

- [ ] **Step 1: Edit the `Model::invoke` doc**

Add the new bullet after the `Err` bullet. Replace the last paragraph. Both texts are in the spec, section "The rule". Keep the `Finish` bullet. In rustdoc, keep the link `` [`CancellationToken`] `` one time: write "When the [`CancellationToken`] fires, implementations MUST end the stream".

- [ ] **Step 2: Edit the book**

Replace the sentence "Implementations that cannot honor cancellation MUST still terminate the stream when the `CancellationToken` fires, ending it without emitting `Finish`." with the text in the spec, section "Book text". Keep the sentences before it and the "restate" sentence after it.

- [ ] **Step 3: Edit the `EventAfterCancel` doc**

Replace its second paragraph with:

```rust
/// The rule covers `Ok` and `Err` items. It is the `Model::invoke` contract
/// (`core/src/model.rs`, SMA-959). It came from the SMA-894 decision: no
/// stream item after a cancel.
```

- [ ] **Step 4: Verify**

```bash
cargo fmt --all -- --check
cargo test -p paigasus-helikon-provider-stream-conformance --all-features
cargo test -p paigasus-helikon-core --all-features --doc
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
mdbook build docs/book
bash scripts/check-book-sync.sh
grep -rn "cannot honor cancellation" crates docs/book/src
```

Expected: each command passes. The `grep` finds nothing. If `mdbook` is not installed, report that and do not install it.

- [ ] **Step 5: Commit**

```bash
git add crates/paigasus-helikon-core/src/model.rs docs/book/src/concepts/model-providers.md tests/provider-stream-conformance/src/lib.rs
git commit -m "docs(core): SMA-959 state that no stream item follows a cancel"
```
