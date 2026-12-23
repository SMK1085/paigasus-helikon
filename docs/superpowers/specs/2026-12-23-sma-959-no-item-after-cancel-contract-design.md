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
///   to each `poll_next` call that starts after the token fires. Only a
///   `poll_next` call that was in progress when the token fired can still
///   return its item, also a `Finish`. A `next().await` that was pending when
///   the token fired polls again, so the rule applies to it.
```

The `Finish` bullet stays as it is. This text replaces the last paragraph
("Implementations that cannot honor cancellation MUST still ..."):

```rust
/// When the token fires, implementations MUST end the stream, also when the
/// provider has no cancel operation. In that case, drop the underlying
/// connection. A stream that waits for the provider MUST wake and end, so a
/// token check only before each yield is not sufficient. These rules cover the
/// stream only. If the token fires before `invoke` returns, `invoke` can return
/// an `Err` or a stream with no items.
```

Why the limit is one `poll_next` call:

- A cancel can come from another thread between the last token check and the
  return of the item. No implementation can prevent that.
- The conformance suite tests this form. `CancelOnItem` cancels on receipt of an
  item, and the next poll must give no item. `CancelMidGeneration` cancels a
  parked stream, and the stream must end.

### Book text

In `docs/book/src/concepts/model-providers.md`, this text replaces the sentence
"Implementations that cannot honor cancellation MUST still terminate ...". The
`Finish` and `Err` sentences before it and the "restate" sentence after it stay.

```markdown
  After the `CancellationToken` fires, the stream MUST NOT yield any item: no
  `Ok` event (`Usage` and `Finish` included) and no `Err`. The `Usage`
  exception after an `Err` does not apply after a cancel. Only a `poll_next`
  call that was in progress when the token fired can still return its item.
  Implementations MUST end the stream when the token fires, also when the
  provider has no cancel operation. A stream that waits for the provider MUST
  wake and end, so a token check only before each yield is not sufficient.
```

## `RetryingModel`

In `crates/paigasus-helikon-runtime-tokio/src/retry.rs`, the inner
`invoke(...).await` runs inside the stream with no token race. This breaks the
contract in two ways:

1. **An item after a cancel.** When the inner `invoke` returns `Err` and the
   policy gives no retry, the stream yields the `Err` with no token check.
   Example: Gemini with `Auth::Token` returns `Err(Unavailable)` when the token
   fired, and `max_attempts(1)` then yields it.
2. **No end after a cancel.** While the inner `invoke` is pending, the stream
   does not see the token. No provider in this repository causes this, but a
   third-party `Model` can.

Fix:

- Race the inner `invoke` with the token in a `biased` select. The `invoke` arm
  is **first**. So a token that already fired still lets the inner `invoke` run
  once, and the attempt count does not change. A pending `invoke` ends the
  stream when the token fires.
- In the `None` arm of the policy match, return if `cancel.is_cancelled()`,
  before the yield.
- Rewrite the comment above the call. It says that the call is not raced and
  that a cancel is honoured at two points.

The other yields follow a `biased` select that checks the token first, in the
same poll. They do not change.

Tests (each must fail before the fix):

- `prefired_cancel_hides_an_invoke_error`: `Resp::InvokeErr(QuotaExceeded)`,
  token fired before the first poll. The stream ends with no item, and
  `calls() == 1`. The control is the existing
  `quota_exceeded_from_invoke_is_not_retried`.
- `cancel_during_a_pending_invoke_ends_stream`: the inner `invoke` never
  returns. The token fires while the stream waits. The stream ends with no item,
  and `calls() == 1`. A timeout limits the test, so that it fails and does not
  hang.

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
- PR title: `fix(core): SMA-959 state that no stream item follows a cancel and fix
  RetryingModel`. The title becomes the changelog line of each touched crate, so
  it names the behavior change.
- No README edit: the public API and the usage do not change.

## Verification

- `cargo test -p paigasus-helikon-runtime-tokio -p paigasus-helikon-provider-stream-conformance --all-features`
- `cargo fmt --all -- --check`, workspace clippy, and
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps`
- `mdbook build docs/book`, `scripts/check-book-sync.sh`, and markdownlint with
  explicit paths (a worktree path is excluded from the default glob)

## Challenge log (Stage 2, 2026-12-23)

Verdict: APPROVE WITH CHANGES. No BLOCKER. All findings are folded in:

- MAJOR: the rule names `poll_next`, covers a pending `next().await`, and says
  that a waiting stream must wake.
- MAJOR: `RetryingModel` also races the inner `invoke`, with a second test.
- MINOR: the comment above the inner `invoke` changes.
- MINOR: the spec gives the exact book text.
- MINOR: the PR title names `RetryingModel`.

One difference from the proposal: the token check stays in the `None` arm. The
challenger proposed it directly after the select. The result is the same, and
the comment in `prefired_cancel_ends_stream_before_backoff` stays correct.
