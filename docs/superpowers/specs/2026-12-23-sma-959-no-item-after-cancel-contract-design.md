# SMA-959: the `Model::invoke` contract says that no item comes after a cancel

Date: 2026-12-23. Size: small change.

## Intent

The `Model::invoke` doc (`crates/paigasus-helikon-core/src/model.rs`) forbids
only `Finish` on a cancel. The six provider loops and the conformance suite
(`EventAfterCancel`) use a stricter rule: no item at all. A third-party
implementor reads only the public contract, so the contract must state the rule.

## Goals

1. The `Model::invoke` doc states the strict rule and keeps the `Finish` rule.
2. The mdBook page `concepts/model-providers.md` states the same rule.
3. `RetryingModel` obeys the rule.
4. The doc of `EventAfterCancel` no longer says that the suite is stricter than
   the core contract.

## Non-goals

- No change to a provider loop, to the agent loop or to `runtime-temporal`.
- No change to what `invoke` itself returns after a cancel.
- No new conformance scenario.
- No change to `RequestLog` in `tests/deferral-testkit`. It ignores the token,
  but it is an unpublished test helper.

## The rule

In the event-ordering list, a new bullet after the `Err` bullet:

```rust
/// - After the `cancel` token fires, the stream MUST NOT yield any item: no
///   `Ok` event (`Usage` and `Finish` included) and no `Err`. The `Usage`
///   exception after an `Err` does not apply after a cancel. The rule applies
///   to each poll of the stream that starts after the token fires. A poll that
///   was in progress when the token fired can still return its item.
```

The `Finish` bullet stays as it is. This text replaces the last paragraph
("Implementations that cannot honor cancellation MUST still ..."):

```rust
/// When the token fires, implementations MUST end the stream, also when the
/// provider has no cancel operation. In that case, drop the underlying
/// connection. These rules cover the stream only. If the token fires before
/// `invoke` returns, `invoke` can return an `Err` or a stream with no items.
```

Why "each poll that starts after the token fires":

- A cancel can come from another thread between the last token check and the
  return of the item. No implementation can prevent that.
- The conformance suite tests exactly this form: the consumer cancels on receipt
  of an item, and the next poll must give no item.

The book replaces its cancel sentences with the same rule in prose. It keeps the
statement that it restates the contract of `Model::invoke`.

## `RetryingModel`

In `crates/paigasus-helikon-runtime-tokio/src/retry.rs`, the inner `invoke` is
not raced with the token. When it returns `Err` and the policy gives no retry,
the stream yields the `Err` with no token check. Example: Gemini with
`Auth::Token` returns `Err(Unavailable)` when the token fired, and
`max_attempts(1)` then yields it.

Fix: in that `None` arm, return if `cancel.is_cancelled()`, before the yield.
The attempt count does not change: the inner `invoke` still runs once with a
token that already fired. The other yields follow a `biased` select that checks
the token first, so they do not change.

Test: `prefired_cancel_hides_an_invoke_error`. The script is
`Resp::InvokeErr` with an error that the policy does not retry. The test cancels
the token before the first poll. It asserts that the stream ends with no item
and that the inner model had one call. The test must fail before the fix. An
existing or new control shows that the same error is yielded with no cancel.

## `EventAfterCancel` doc

The doc in `tests/provider-stream-conformance/src/lib.rs` says that the rule is
stricter than the core contract text. Replace this with: the rule is the
`Model::invoke` contract (SMA-959), and it came from the SMA-894 decision.

## Approaches

- **A. Doc, book and the `RetryingModel` fix in one PR (chosen by Sven,
  2026-12-23).** The contract is true for every published `Model`
  implementation that the search found. The PR is no longer docs only.
- **B. Doc and book only, with a new issue for `RetryingModel`.** The PR stays
  as the ticket describes it, but the SDK publishes a contract that its own
  decorator breaks.

## Release and docs

- No hand-made version bump. release-plz gives patch bumps.
- PR title: `fix(core): SMA-959 state that no stream item follows a cancel`.
- No README edit: the public API and the usage do not change.

## Verification

- `cargo test -p paigasus-helikon-runtime-tokio -p paigasus-helikon-provider-stream-conformance --all-features`
- `cargo fmt --all -- --check`, workspace clippy, and
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`
- `mdbook build docs/book`, `scripts/check-book-sync.sh`, and markdownlint with
  explicit paths (a worktree path is excluded from the default glob)
