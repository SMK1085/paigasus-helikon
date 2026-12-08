# Tracing test capture

> **Scope:** why a test that captures `tracing` events can fail at random, and
> how the tests in this repository avoid it (SMA-619, SMA-904, SMA-906).
> This runbook is **not** linked from the public mdBook. It holds the mechanism
> and the incident history.

Three crates have a `src/test_tracing.rs` module:
`paigasus-helikon-providers-openai`, `paigasus-helikon-providers-litellm` and
`paigasus-helikon-providers-bedrock`. Each module installs one process-global
capture subscriber for the unit tests of its crate. Each module points to this
page by path. This page holds the mechanism, with source line numbers.

## The mechanism

Paths: `TC` is `tracing-core-0.1.36/src`. `TR` is `tracing-0.1.44/src`. Line
numbers are valid for these versions only. Read the source again after a bump.

- Before any `Dispatch::new`, the global max level is `OFF`
  (`TC/metadata.rs:245`). A `warn!` does not register its callsite.
  `has_just_one` starts as `true` (`TC/callsite.rs:538-541`).
- `DefaultCallsite::register` (`TC/callsite.rs:308-323`) computes the first
  interest with `DISPATCHERS.rebuilder()` (`TC/callsite.rs:544-549`). The
  result is `JustOne` when `has_just_one` is true. Otherwise it is `Read`.
- `JustOne` asks `dispatcher::get_default` of the **calling** thread
  (`TC/callsite.rs:561-566`). `Read` and `Write` ask every live registered
  dispatcher (`TC/callsite.rs:567-571`).
- With no live registered dispatcher, `Read` and `Write` give `never`
  (`TC/callsite.rs:496-505`).
- `has_just_one` changes only in `register_dispatch`
  (`TC/callsite.rs:551-557`). It is true when at most one dispatcher was live
  at the last `Dispatch::new`.
- `Dispatch::new` (`TC/dispatcher.rs:472-481`) calls `register_dispatch`. This
  rebuilds every registered callsite with the `Write` rebuilder
  (`TC/callsite.rs:484-488`). So it repairs an old `never` for every live
  dispatcher.
- Each rebuild sets the max level to the highest hint of the dispatchers that
  it asks, starting from `OFF` (`TC/callsite.rs:407-421`). A rebuild with no
  live dispatcher sets it to `OFF`. Dropping a dispatcher does not change it.
- `rebuild_interest_cache()` uses the same rebuilder as a registration
  (`TC/callsite.rs:222-224`). Under `JustOne` on a thread with no capture, it
  writes `never` to every callsite. This is the SMA-619 failure mode.
- Under `JustOne`, `register` computes and stores the interest with no lock
  (`TC/callsite.rs:316-320`, `497-506`). A `never` computed before a
  `Dispatch::new` can be stored after that rebuild.
- `get_default` gives the no-op dispatcher when the thread is re-entrant or
  its thread-local storage is gone (`TC/dispatcher.rs:389-397`).
- `tracing::subscriber::set_global_default` (`TR/subscriber.rs:42`) calls
  `Dispatch::new` **before** `dispatcher::set_global_default` stores the
  global (`TC/dispatcher.rs:299-327`). Between the two calls, the max level is
  raised, but the default of every thread is still the no-op dispatcher.

**The cause, in one rule.** A callsite caches `never` when its interest is
computed on a thread whose effective default is not a capture (`JustOne`), or
when no registered dispatcher is live (`Read` or `Write`). A `never` computed
before a rebuild can be stored after it. A later `Dispatch::new` repairs it.

## The two failure windows

- **Scoped capture.** A scoped capture is the only live dispatcher. A sibling
  test with no subscriber reaches the callsite for the first time. It
  registers under `JustOne`, asks its own no-op default, and caches `never`.
  The capture test then skips its `warn!`. This is the SMA-904 failure.
- **Global capture, during install.** A thread registers the callsite between
  `Dispatch::new` and the global store inside `set_global_default`. It caches
  `never`. Nothing repairs it without a later rebuild.

Before any `Dispatch` exists, an unsubscribed first hit does not register. So
it is not the cause in that state.

## Why the provider crates use one global capture

All three `test_tracing.rs` modules follow the same design:

1. They install one global capture subscriber, once per process.
2. `start()` calls `tracing::callsite::rebuild_interest_cache()` on every
   call, after the install. This repairs a `never` that a thread cached in the
   install window.
3. `start()` asserts that the active dispatcher on the calling thread is the
   capture (`Layered<WarnCapture, Registry>`). If another subscriber won the
   global slot, the test panics. Without the assertion, the buffer stays empty
   and a negative test passes with no capture.

The SMA-619 fix also rebuilt the cache, and it still failed 35 times in 200
runs (litellm). That rebuild ran while each test used a scoped subscriber.
With a scoped capture, a rebuild does not close the window. A sibling with
no capture can register the callsite, or store a stale `never`, after the
rebuild and before the capture test's `warn!`. A rebuild on a thread with no
capture also writes `never`. With a global capture, every thread has the capture as its default. A
rebuild on any thread computes the interest from the capture, so it cannot
give `never` for an enabled level.

There are two exceptions. A caller whose scoped default is `Dispatch::none()`
can still compute `never`. A re-entrant caller can also compute `never`,
because `get_default` gives the no-op dispatcher. This applies only while some
thread has a scoped default. With no scoped default, `get_default` takes the
fast path to the global (`TC/dispatcher.rs:383-386`). The tests do not do
either.

Use only one global capture in each crate. A second `set_global_default` fails,
and the assertion above reports it.

The rule for the same thread: the capture buffer is thread-local. A test must
emit the events it asserts on its own thread. Events from a spawned thread go
to the buffer of that thread, so they are not in the buffer of the test. An
async test must use the default current-thread `#[tokio::test]`. Do not add a
scoped subscriber in a test of these crates, because it changes the thread
default and brings back the `JustOne` window.

## Core and facade tracing tests have no window

Two other test binaries capture spans with a scoped dispatcher. Neither can
reach the window (SMA-906 finding).

- `crates/paigasus-helikon-core/tests/workflow_tracing.rs` is its own test
  binary. All five tests reach the asserted spans (`agent.run`,
  `tool.execute`) only inside `run_under_capture`. That function holds a
  `with_default` scope. It builds and drops a current-thread Tokio runtime
  inside the scope (`workflow_tracing.rs:126-132`). Core `src` has no Tokio
  spawn, no `spawn_blocking`, and no scoped dispatcher. Its one
  `thread::spawn` is in a `#[cfg(test)]` unit test in `state.rs`, which is
  another binary. `tests/common` starts no thread.
- `crates/paigasus-helikon/tests/otel_spans.rs` is its own test binary. Both
  tests use `#[tokio::test(flavor = "current_thread")]`. They poll all the
  work inside the `set_default` guard, with no `.await` after it
  (`otel_spans.rs:104-173`, `257-302`).

So every thread that registers an asserted callsite has a live capture as its
own default. Under `JustOne`, the interest comes from that capture. Under
`Read`, the capture is in the live list. A dispatcher that drops at the same
time is either kept alive for the call or skipped. No path gives `never`.

Two changes can open the window later:

- A new test in one of these binaries reaches an asserted span with no capture
  of its own.
- Core code creates an asserted span on a `spawn_blocking` thread or a
  `std::thread` **and** also on the test thread. A test that runs alone can
  then cache `never`. If a span moves fully off the test thread, the tests
  fail on every run. That case is safe, because the failure is not random.

The two test files were not changed. An edit to a file in `tests/` gives core a
patch release, and release-plz then cascades a patch release to every crate
that depends on core. One comment in a test file does not justify that.

## How to prove the hardening

Run these proofs by hand for openai and litellm. Do not commit them. Run each
test alone with `--exact`.

**(a) The assertion.**

1. Call `tracing::subscriber::set_global_default(tracing_subscriber::registry())`.
2. Call `test_tracing::start()`.
3. Expect a panic with the assertion message.

**(b) The rebuild.**

1. Call `start()`. Drive the withheld upgrade once, so the callsite
   registers. `rebuild_interest_cache()` changes only callsites that are
   already registered (`TC/callsite.rs:222-224`). Without this step, the proof
   has no effect.
2. On a spawned thread, run the call below, and join the thread:

   ```rust
   tracing::dispatcher::with_default(
       &tracing::Dispatch::none(),
       tracing::callsite::rebuild_interest_cache,
   )
   ```

3. Call `start()` again and drive the withheld upgrade again.
4. Expect one captured warn. With the rebuild line removed from `start()`,
   expect zero.

This works because `Dispatch::none()` does not register. So `has_just_one`
stays true, and `JustOne` asks the scoped no-op dispatcher on that thread.

Measured result on 2026-12-07: openai and litellm both gave n = 1 with the
rebuild line and n = 0 without it. A control run without the poison step gave
n = 1.

**Warning:** proof (b) poisons the callsite cache for the whole process. Never
commit it, and never put it in the shared suite.

## History

- **SMA-619.** The openai and litellm capture test used a scoped capture. It
  lost the race against sibling tests: 52 failures in 200 runs for litellm. A
  rebuild of the interest cache with scoped subscribers only reduced this to 35
  in 200.
- **SMA-904.** The bedrock capture test failed on `windows-latest` (CI run
  47665282683). Bedrock moved to one global capture (PR #451). The author read
  the `tracing` source and found the real cause.
- **SMA-906.** The cause text was wrong in the openai and litellm copies. It
  is now correct in all three copies. The openai and litellm modules got the
  rebuild, the dispatcher assertion and a regression test. Core and facade
  were checked and have no window. This runbook records the result.
