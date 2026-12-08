# SMA-906: correct the tracing cause text, and check core and facade for the same window

Size: a small change. Test-only code, test docs and one runbook. No public API
changes.

## Intent

SMA-904 read the source of `tracing` 0.1.44 and `tracing-core` 0.1.36 and
found the real cause of a flaky capture test. The openai and litellm copies of
`src/test_tracing.rs` still give the old cause, which is not correct. A reader
who trusts that text can make a wrong fix, for example remove a rebuild that is
necessary. The ticket asks for three things:

1. The three `test_tracing.rs` copies give the same, correct cause.
2. A decision on the two bedrock hardening steps for openai and litellm.
3. A check of `crates/paigasus-helikon-core/tests/workflow_tracing.rs` and
   `crates/paigasus-helikon/tests/otel_spans.rs` for the same window, with a
   fix or a record of why the window is not reachable.

## Facts from the source

Paths: `TC` is `tracing-core-0.1.36/src`, `TR` is `tracing-0.1.44/src`.

- Before any `Dispatch::new`, the global max level is `OFF`
  (`TC/metadata.rs:245`), so a `warn!` does not register its callsite.
  `has_just_one` starts as `true` (`TC/callsite.rs:538-541`).
- `DefaultCallsite::register` (`TC/callsite.rs:308-323`) computes the first
  interest with `DISPATCHERS.rebuilder()` (`TC/callsite.rs:544-549`). That
  gives `JustOne` when `has_just_one` is true, else `Read`.
- `JustOne` asks `dispatcher::get_default` of the **calling** thread
  (`TC/callsite.rs:561-566`). `Read` and `Write` ask every live registered
  dispatcher (`TC/callsite.rs:567-571`).
- With no live registered dispatcher, `Read` and `Write` give `never`
  (`TC/callsite.rs:496-505`).
- `has_just_one` changes only in `register_dispatch`
  (`TC/callsite.rs:551-557`). It is true when at most one dispatcher was live
  at the last `Dispatch::new`.
- `Dispatch::new` (`TC/dispatcher.rs:472-481`) calls `register_dispatch`, which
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
  global (`TC/dispatcher.rs:299-327`). Between the two, the max level is
  raised, but the default of every thread is still the no-op dispatcher.

**The cause, in one rule.** A callsite caches `never` when its interest is
computed on a thread whose effective default is not a capture (`JustOne`), or
when no registered dispatcher is live (`Read`/`Write`). A `never` computed
before a rebuild can be stored after it. A later `Dispatch::new` repairs it.

Two cases matter for the tests here:

- **Scoped capture.** A scoped capture is the only live dispatcher. A sibling
  test with no subscriber reaches the callsite for the first time. It
  registers under `JustOne`, asks its own no-op default, and caches `never`.
  The capture test then skips its `warn!`. This is the SMA-904 failure.
- **Global capture, during install.** A thread registers the callsite between
  `Dispatch::new` and the global store inside `set_global_default`. It caches
  `never`, and nothing repairs it without a later rebuild.

## Decisions

### D1. openai and litellm: same cause text as bedrock

The module docs of all three copies get the same sections, in the same words,
except for the crate history:

1. **Why one shared, process-global subscriber.** The cause bullets from the
   rule above. Short, with line numbers into `tracing-core`.
2. **Crate history.** bedrock: the SMA-904 sibling
   `native_text_then_blank_anchor_gives_no_braces` and CI run 47665282683.
   openai and litellm: SMA-619 added the capture test
   `withheld_upgrade_warn::a_withheld_upgrade_warns_once_naming_the_discarded_id`
   with a scoped capture. Sibling tests in the same module reach the same
   withheld-upgrade `warn!` with no capture (litellm:
   `complete_args_on_both_deltas_fail_the_turn_when_withheld`,
   `withheld_upgrades_make_parallel_blank_calls_fail_loudly`,
   `a_real_id_does_not_replace_a_blank_one_after_the_key_emitted`,
   `the_gate_fires_on_an_args_only_emission`; openai: the
   implementer names them from `backend/chat.rs`, or says that SMA-619 did not
   record them). Keep the measured numbers (52 in 200 for litellm, the openai
   copy never failed) and the `test (macos-latest, stable)` leg.
3. **Why `start` rebuilds the interest cache on every call.** From bedrock.
4. **This is not the rejected SMA-619 approach.** From bedrock. This section
   must explain the old "35 in 200" number: with a scoped capture, a rebuild
   does not close the window. A sibling with no capture can register the
   callsite, or store a stale `never`, after the rebuild and before the
   capture test's `warn!`. A rebuild on a thread with no capture also writes
   `never`. With a global capture, a rebuild from a normal thread cannot give
   `never` for an enabled level.
5. **Why only one global per crate.** From bedrock.
6. **The same-thread rule.** From bedrock.
7. **The dispatcher assertion.** From bedrock.
8. openai only: keep the DEBUG-capture paragraph (SMA-893) at the top.

The old openai and litellm text has three false parts. The new text must not
repeat them, and must not make the opposite blanket claim:

- "computed against whichever dispatcher happened to be current". True only
  under `JustOne`.
- "no later thread-local subscriber can ever observe it". False. The next
  `Dispatch::new` repairs it.
- The old text ignores that before any dispatcher exists, the callsite does
  not register at all.

Also correct three sentences in the bedrock copy that are too broad:

- "So an unsubscribed first hit is not the cause" (`:9-11`). Make it: before
  any `Dispatch` exists, an unsubscribed first hit does not register, so it
  is not the cause in that state.
- "Only one dispatcher is live" (`:17`). Make it: at most one dispatcher was
  live at the last `Dispatch::new`.
- "a rebuild cannot compute `never` for an enabled level" (`:47-48`). Add the
  two exceptions: a caller whose scoped default is `Dispatch::none()`, and a
  re-entrant caller.
- Remove the sentence that the openai and litellm copies have neither the
  rebuild nor the assertion (`:49-50`). It is no longer true.

### D2. openai and litellm: add both hardening steps (my call)

Add to `start()` in both copies, the same as bedrock:

- `tracing::callsite::rebuild_interest_cache()` on every call, after the
  install. Reason: the global-capture install window exists in these crates
  too. Cost: one lock and a walk of the callsite list per `start()`.
- An assertion that the active dispatcher on the calling thread is
  `Layered<WarnCapture, Registry>`. Reason: today a lost
  `set_global_default` gives an empty buffer, and the negative tests
  (`translate/request.rs` in both crates) then pass with no capture. The
  assertion makes that fail. This replaces the "allowed to fail" doc
  paragraph on `start()`, and adds a `# Panics` section.
- Use `CAPTURED.try_with` in `on_event`, as bedrock does, so an event during
  thread shutdown does not panic.

Also add a regression test to each crate, like the bedrock
`anchor_warn_is_captured_after_another_thread_registers_it`: call `start()`,
drive a withheld upgrade on a spawned thread and join it, then drive one on
the test thread and assert one captured warn. It fails if the module goes
back to a scoped capture and the test runs alone with `--exact`.

Rejected: text only, no hardening. It leaves a known window open in two crates
and keeps a vacuous-pass path for negative tests. Rejected: move the three
copies into one shared crate. A shared dev-dependency crate is more work than
the ticket asks for, and openai captures DEBUG while the others capture WARN.

### D3. core and facade: no window, record why

Finding: neither binary can reach the window.

- `workflow_tracing.rs` is its own test binary. All five tests reach the
  asserted spans (`agent.run`, `tool.execute`) only inside
  `run_under_capture`. That holds a `with_default` scope and builds and drops
  a current-thread Tokio runtime inside it (`workflow_tracing.rs:126-132`).
  Core `src` has no Tokio spawn, no `spawn_blocking`, and no scoped
  dispatcher. Its one `thread::spawn` is in a `#[cfg(test)]` unit test in
  `state.rs` (another binary). `tests/common` starts no thread.
- `otel_spans.rs` is its own test binary. Both tests use
  `#[tokio::test(flavor = "current_thread")]` and poll all the work inside the
  `set_default` guard, with no `.await` after it (`otel_spans.rs:104-173`,
  `257-302`).
- So every thread that registers an asserted callsite has a live capture as
  its own default. Under `JustOne`, the interest comes from that capture.
  Under `Read`, the capture is in the live list. A dispatcher that drops at
  the same time is either kept alive for the call or skipped. No path gives
  `never`.

What can open the window later:

- A new test in one of these binaries that reaches an asserted span with no
  capture of its own.
- Core code that creates an asserted span on a `spawn_blocking` thread or a
  `std::thread` **and** also on the test thread. A test that runs alone can
  then cache `never`. (If a span moves fully off the test thread, the tests
  fail on every run, which is safe.)

**Where to record it (my call).** In a new runbook,
`docs/runbooks/tracing-test-capture.md`, and in a comment on SMA-906 that I
post before the PR opens. The two test files do not change.

Reason: `tests/` is inside the core package (no crate sets `include`). An edit
to `workflow_tracing.rs` gives core a patch release, and release-plz then
cascades a patch release to every crate that depends on core, for one comment
in a test file. The runbook is not in any package. The runbook also holds the
mechanism in one place, with the source line numbers, and the manual proof
recipe from the Verification section. Each `test_tracing.rs` keeps the short
correct cause and points to the runbook by path, in plain text (not an
intra-doc link, because no gate checks links in `#[cfg(test)]` modules).

## Non-goals

- No change to library code or public API. No mdBook or crate README edit;
  this is test-only, as a conscious call.
- No change to `workflow_tracing.rs` or `otel_spans.rs`.
- No move of the scoped core and facade captures to a global subscriber, and
  no new helper in `otel_spans.rs`.

## Verification

Gates (must pass):

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-features --all-targets -- -D warnings`
- `cargo test -p paigasus-helikon-providers-openai --lib`,
  `-p paigasus-helikon-providers-litellm --lib`,
  `-p paigasus-helikon-providers-bedrock --lib`
- `cargo test -p paigasus-helikon-core --test workflow_tracing` and
  `cargo test -p paigasus-helikon --all-features --test otel_spans`
- `npx markdownlint-cli2` on the new runbook and this spec (explicit paths;
  confirm "Linting: N files").

No gate checks the doc text or intra-doc links in the `#[cfg(test)]`
`test_tracing` modules, so a reviewer must read them.

Stress: run the openai and litellm lib suites 200 times each, unfiltered.
Expect zero failures.

Temporary proofs (run, record the result in the PR, do not commit). For each
of openai and litellm, run alone with `--exact`:

- **(a) Assertion.** Call
  `tracing::subscriber::set_global_default(tracing_subscriber::registry())`,
  then `test_tracing::start()`. Expect a panic with the assertion message.
- **(b) Rebuild.** Call `start()`, then drive the withheld upgrade once, so
  the callsite is registered. (`rebuild_interest_cache()` changes only
  registered callsites. Without this step the poison has no effect; the first
  run of this proof showed that.) On a spawned thread, run
  `tracing::dispatcher::with_default(&tracing::Dispatch::none(), tracing::callsite::rebuild_interest_cache)`
  and join it. Call `start()` again and drive the withheld upgrade. Expect one
  captured warn. With the rebuild line removed from `start()`, expect zero.
  This works because `Dispatch::none()` does not register, so `has_just_one`
  stays true and `JustOne` asks the scoped no-op dispatcher. It poisons the
  cache for the whole process, so it must never be in the shared suite.

## Commits and release

- `test(providers): SMA-906 ...` for the three provider files
  (`providers-litellm` is not an allowed scope in `.versionrc`).
- `docs(docs): SMA-906 ...` for the runbook (`runbooks` is not an allowed
  scope in `.versionrc`; `docs` is).
- `docs(specs)` / `docs(plan)` for the design artifacts.
- release-plz bumps by file path. openai, litellm and bedrock each get a patch
  bump for test-only changes, and the facade gets its cascade. Core does not.
  This is harmless, as with SMA-904 (PR #451). No hand bump.
