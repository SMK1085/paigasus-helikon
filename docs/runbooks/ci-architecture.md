# CI Architecture Reference

> **Scope:** why the CI, integration and supply-chain workflows are shaped the way
> they are, and the incidents that shaped them (SMA-306/330/335/452/457/458/479/486/487/581/618/623/687/1027).
> This runbook is **not** linked from the public mdBook — it lives standalone under
> `docs/runbooks/` to avoid linkcheck coupling. It holds the *rationale and incident
> history*; the operative rules stay in `CLAUDE.md`.

## Workflow inventory

`.github/workflows/ci.yml` runs nine jobs on every PR (the `commits` job is PR-only; the other eight also run on push to `main`): `fmt`, `clippy`, `test` (matrix: `{ubuntu, macos, windows} × {stable, 1.95}`, `fail-fast: false`), `build-no-default-features` (SMA-452: `cargo build --no-default-features` for both `paigasus-helikon-runtime-axum` and `paigasus-helikon-runtime-actix`, catching `openapi`-feature-gating regressions, plus a `cargo tree` assertion that axum does not leak into the `runtime-actix` feature graph, and (SMA-623) a `cargo tree` assertion that `vendored-protox` is active for the Temporal protos, and (SMA-822) a `cargo tree` assertion, `scripts/check-sqlite-scope.sh`, that `libsqlite3-sys` is absent from `sessions-postgres` and from the facade with only `sessions-postgres`, and present in `sessions-sqlite` and in `evals --features trace-sqlite`, and (SMA-897) a `cargo check` of `paigasus-helikon-providers-openai` with async-openai's `middleware` feature, which adds the `OpenAIError::Boxed` variant), `docs` (with `RUSTDOCFLAGS=-D warnings`), `doc-coverage` (nightly rustdoc `--show-coverage`, aggregated by `scripts/check-doc-coverage.sh`, gated at `DOC_COVERAGE_THRESHOLD` — default 80%), `commits` (SMA-335: `convco check` against the PR's commit range, gated by `if: github.event_name == 'pull_request'`), `sessions-it` (SMA-330: Postgres/Redis session integration suite, path-filtered, on both PR and push to `main`), and `markdown-lint` (SMA-581: `markdownlint-cli2` over every published Markdown surface, with the gated file set and rule policy in `.markdownlint-cli2.jsonc`; deliberately not path-filtered, because a path-filtered *required* check never reports on a PR touching no Markdown and blocks it forever). The `paigasus-helikon-cli` crate is excluded from both the `missing_docs` lint and the coverage aggregator until its public API stabilizes. Three of the six `test` legs are **required** — `ubuntu`, `macos` and `windows` on `stable`; the three `1.95` legs are signals. Windows was promoted in SMA-569: it is the only gate that exercises `spawn_capped`'s Windows timeout path (`cmd /C` spawning plus a `TerminateProcess`-based kill, which has no process-group semantics and assigns a real exit code), and the unix legs cannot fail on that path — SIGKILL makes `ExitStatus::code()` return `None` whether or not the bug is present, so a unix-only assertion is characterization, not regression.

## Namespace sandbox tests (SMA-920)

The `ubuntu-latest` legs of the `test` job (both `stable` and `1.95`) run the namespace sandbox tests of `paigasus-helikon-tools` after `cargo test --workspace`. That earlier step runs without `HELIKON_TEST_ROOTFS`, so the namespace tests skip there. These steps carry `if: runner.os == 'Linux'`:

1. `os sandbox tools` checks that `script` (util-linux) and `jq` exist and installs them with `apt-get` if one is missing. The `ubuntu-24.04` image has both today, but the job must not depend on that. `harden_pty_ioctl_and_tty` fails without `script`.
2. `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` lifts the AppArmor limit on unprivileged user namespaces. Ubuntu 24.04 sets the limit by default.
3. `sudo bash scripts/make-test-rootfs.sh "$RUNNER_TEMP/rootfs" "$(id -u)"` makes the test root filesystem. The runner uid owns `helper/`.
4. `find the os sandbox test binary` gets the path with `cargo test --workspace --all-features --no-run --message-format=json | jq`. It uses the artifacts of the earlier `cargo test --workspace` step and builds nothing. Do not add `-p` or `--test`: each of them selects other dependency features. After a full workspace build, `-p paigasus-helikon-tools` compiled 99 crates again and `--workspace --test os_sandbox_ns` compiled 97, about 800 MB each (measured on linux/arm64). `rust-cache` would keep this second set. The step fails when the jq output is not exactly one path.
5. `os sandbox namespace tests` runs this binary in `crates/paigasus-helikon-tools`, with `HELIKON_REQUIRE_NAMESPACES=1` and `HELIKON_TEST_ROOTFS`. With the first variable a skip is a failure. Neither name starts with `CARGO_` or `RUST`, so the rust-cache key does not change.
6. `os sandbox probe with a masked /proc` runs `<binary> --probe-only` in an `ubuntu:<VERSION_ID>` container with `seccomp=unconfined`, `apparmor=unconfined` and the runner uid. The container masks `/proc`. The mode exits 0 only when the probe outcome is `Ok` and `proc_available` is `Some(false)`. The full suite does not run there, because two end-to-end tests read `/proc`. The image version follows the runner, so the glibc stays the same when `ubuntu-latest` moves. The step pulls the image in its own command, with at most three tries and a 5 s wait between them, and then runs `docker run --pull=never`. A failed third pull fails the step.

These steps run in the required `ubuntu-latest` legs and can fail for reasons outside this repository: the pull of the `ubuntu` image from Docker Hub, `apt` (only when a tool is missing), and the `sysctl` on an image without the AppArmor key. For a pull error, the first action is to rerun the job. A repeated `sysctl` error means that `ubuntu-latest` moved to an image without the key; read the key list with `sysctl -a` before you change the step.

These steps prove the namespace setup, the mounts, the hardening and the x86_64 seccomp table, including the `x32` and `int80` kills. They also prove that the probe reports a masked `/proc` correctly. Only a real runner shows the AppArmor sysctl, x86_64 execution and the IA-32 emulation behaviour. Docker Desktop on arm64 cannot show them.

`integration.yml` also has the signal-only job `os-sandbox-arm`, on `ubuntu-24.04-arm`. It is the only check of the aarch64 seccomp table. The x86_64 rows run only in the ubuntu legs of `ci.yml`. The job uses the same path-filter pattern as the other jobs, with the filter `crates/paigasus-helikon-tools/**`, `scripts/make-test-rootfs.sh`, the root `Cargo.toml`, `Cargo.lock` and `integration.yml`. It also runs on the nightly cron and on `workflow_dispatch`. It makes the same host setup as the ubuntu legs. Then it runs `cargo test -p paigasus-helikon-tools --all-features` with `--lib` and with `--test os_sandbox_ns`, because it has no earlier workspace build whose binary it can use. It does not run the masked `/proc` step. It uses no `rust-cache`, because the cache budget is fixed and a cold build is acceptable for a job that is not required. It is not in `main-protection-checks.json` and never uses `continue-on-error`.

## Workflow permissions

`ci.yml` declares `contents: read` plus `pull-requests: read` — the latter for `sessions-it`'s `dorny/paths-filter`, which calls `pulls.listFiles` on PR events (SMA-487); the workflow comment carries the rationale and the reason it must not be minimised away.

`release-plz.yml` makes its own token with `actions/create-github-app-token`. This App token requests `contents`, `pull-requests` and `workflows` write (SMA-745). The `workflows` permission is necessary because GitHub refuses to create a ref at a commit that is behind workflow-file changes on `main`, unless the token has it. The job also sets `environment: release`, and the release secrets are environment secrets that only `main` can read. The "report release gaps" step uses `github.token`, not the App token, because the App token can be the cause of the failure. See `docs/runbooks/release-ascend.md`.

## integration.yml — the signal-only tier

`.github/workflows/integration.yml` (SMA-457) runs four **signal-only** jobs — `temporal-it`, `litellm-it`, `agentcore-image` and `os-sandbox-arm` — on PR, push to `main`, a nightly cron at 05:00 UTC, and `workflow_dispatch`. Deliberately **not** in `ci.yml`: `temporal-it` is *expected* to flake while it earns promotion (its crash-resume test aborts a real worker against wall-clock activity timeouts), and a failing job makes its whole workflow run conclude `failure` whether or not it is required — so keeping these out of `ci.yml` is what stops "ci is red on `main`" from becoming meaningless. None of the four jobs appears in `main-protection-checks.json`; **"signal-only" means *not listed as required*, never `continue-on-error`** — that would report green unconditionally and remove the signal rather than weaken it.

All four use **step-level `if:` guards**, not a job-level one, for the same reason `sessions-it` does: a skipped *job* reports no status at all, which blocks every PR the moment the context is promoted to required. `dorny/paths-filter` needs a diff base that `schedule` and `workflow_dispatch` do not provide, so the filter step is itself event-guarded and a `decide` step collapses "filter matched" and "manually or nightly triggered" into one output. `agentcore-image` maps `schedule` to `false`. Measured cold on the first CI run, both images build and all four gates run in **~4 minutes**, so this is not a cost decision — re-measuring two numbers that sit far under their budgets every night simply adds no information. `workflow_dispatch` still reaches the job.

`temporal-it` installs a checksum-pinned `temporalio/cli` tarball (version and SHA-256 as literals in the workflow — a checksum fetched from the same host as the artifact would prove only that the download was not corrupted, never its identity; hand-bumped, Dependabot does not track it), runs `temporal server start-dev --headless`, and probes readiness with `temporal operator namespace describe default` rather than `operator cluster health` — the cluster reports healthy *before* the `default` namespace the suite connects to finishes registering, and a namespace-not-found in the first test would look like a real regression. It sets **`HELIKON_REQUIRE_TEMPORAL=1`**, which turns `gate()` in `temporal_live.rs` from a loud skip into a panic. That is load-bearing, not belt-and-braces: a skipped test *passes*, and `cargo test` captures a passing test's output, so without it a job that never reached a server is indistinguishable from a green one (the same reasoning as `HELIKON_REQUIRE_SANDBOX`). It deliberately does **not** retry — unlike `sessions-it`, which is required and retries three times so a flake cannot block a merge. The whole point of the signal-only phase is to measure the flake rate, and a retry loop erases exactly that evidence; the per-run record goes to the job summary. Promotion bar: **≥ 20 executed runs with ≤ 1 flake, or 30 consecutive green nightlies** — at which point `temporal-it` is added to both `main-protection-checks.json` and CONTRIBUTING.md's required-contexts table, and the retry decision is revisited.

`litellm-it` (SMA-523) runs the live suite of the LiteLLM provider, `tests/live.rs`, against a LiteLLM proxy in a local container. The rig needs **no provider key**: each deployment in `tests/fixtures/litellm-it-config.yaml` is a `mock_response`, so no model request leaves the proxy, and the master key is a dummy. The eight tests cover a streaming turn, the classification of context-window, rate-limit and server errors, a wrong key, fallback to a backup deployment, tag routing, and the error envelope with its call-id header. The mocks **cannot cover** streaming tool-call `index`, reasoning fields or mid-stream error frames, so a green run says nothing about them. The job sets `HELIKON_REQUIRE_LITELLM=1`, which turns a skip for a missing `LITELLM_API_BASE` into a panic.

The proxy starts with `docker run`, not with `services:`, because a service container starts before checkout and so cannot mount the config file from the repository. The image pull has up to three attempts and is the only retry in the job; the suite runs once. Before the suite, the proxy must answer `/health/liveliness` and then list `mock-fast` in `/v1/models`: the first says that the process is up, the second that it loaded the config. The job uses **no `rust-cache`**, because a cold build of one provider crate's tests is acceptable for a job that is not required and the cache budget is fixed (SMA-618). It runs on the nightly cron for one reason: the promotion bar counts nightlies. The image is pinned, so a nightly is not expected to find upstream changes.

The suite runs with **`--include-ignored`**, not `--ignored`: if someone removes `#[ignore]` from the tests, `--ignored` runs zero of them and passes. The next step is a **self-test of the guard**. It runs the same command without `LITELLM_API_BASE` and passes only if all three are true: the command fails, the result line says `0 passed`, and the guard's panic text `HELIKON_REQUIRE_LITELLM=1 but LITELLM_API_BASE` appears once for each failed test. The count matters: one test that fails for another reason cannot borrow the panic text of the others. The second condition rejects a failure with another cause, such as a compile error. The third means that every live test must go through `gate()`.

`LITELLM_IMAGE` pins the image by digest; the `main-stable` tag only names the source. It is hand-bumped, and Dependabot does not track it. To bump it, pull `ghcr.io/berriai/litellm:main-stable`, read the index digest with `docker buildx imagetools inspect ghcr.io/berriai/litellm:main-stable` (it prints the index `Digest:` first and the per-platform manifests below it; pin the index digest, not a per-platform one), and run the suite locally as in "Live suite" in the crate README, **with the new digest in place of the one in the README's `docker run` line** — the README still names the old image at this point, and a run against it validates nothing. Then, in one PR, update `LITELLM_IMAGE`, the version and date in its comment, and the image reference in that README section. The version for the comment is the `x-litellm-version` response header of a `/chat/completions` request to the running proxy. A new digest under the same tag is **expected** here, because the tag moves. It is not like a checksum mismatch.

To read the record for promotion, use the job summary. It has the event, the outcomes of `build`, `pull`, `proxy`, `suite` and `guard` (the guard self-test), the suite wall-clock and the image reference. An **executed run** is one where the `suite` step ran: its outcome is `success` or `failure`. A path-filtered run is green and counts for nothing. A run that stopped before the suite (a failed toolchain install, or a red `build`, `pull` or `proxy` step) is an infrastructure failure: it is recorded, but it is not an executed run, so it counts neither for nor against the bar. Twenty failed pulls are not twenty executed runs. A red `suite` step is a flake or a finding and counts against the flake limit. An executed run is green only if the `guard` step passed too. The promotion bar is that of `temporal-it`: **≥ 20 executed runs with ≤ 1 flake, or 30 consecutive green nightlies**.

`agentcore-image` runs on **`ubuntu-24.04-arm`** (free for public repos) because the Dockerfile hardcodes `--platform linux/arm64` — AgentCore's runtime targets are arm64 microVMs, and qemu-emulating a musl build of aws-lc-rs would take an hour-plus per image. It runs `scripts/agentcore-image-check.sh` with `AGENTCORE_COLD_START_LIMIT_MS=250`, because the 50 ms AC was measured on a quiet developer machine and a shared runner is a different measuring instrument; the script prints a loud `NOTE: … this is NOT the AC value` whenever the effective gate differs from the default. **The 30 MB size gate is deliberately not overridable** — it carries the STOP RULE, and an env knob on it would be precisely the quiet relaxation that rule exists to prevent. The Dockerfile's builder `RUN` uses BuildKit cache mounts so the second image reuses the first's compiled dependencies (~40–50% off the second build; no help to the first, and no persistence across runs — every job gets a fresh runner). **The `cp` out of `target/` must stay inside that same `RUN`**: a cache mount is not part of the image filesystem, so splitting it would silently produce an image with no binary in it.

### Debug info, and why it is a cache-key input

Every cache-bearing workflow sets `CARGO_PROFILE_DEV_DEBUG: line-tables-only` at
the workflow level (SMA-618 PR 2). The `test` profile inherits `dev`, so this
covers `cargo test` as well as `build`, `clippy` and `doc`.

It is not a micro-optimisation. Measured on the 40 largest `.rlib` files of a
real workspace target dir — 2.40 GiB uncompressed — comparing as-built against
`strip -S` and packing with `zstd -3`, the compression GitHub's cache uses:

| | Uncompressed | zstd -3 |
| -- | -- | -- |
| As built | 2.40 GiB | 0.374 GiB |
| Stripped | 0.79 GiB | 0.078 GiB |

**79% of the compressed bytes were debug info.** `line-tables-only` keeps file
and line numbers in panic backtraces — so a Windows-only or macOS-only failure is
still localizable from the log — while dropping the variable and type information
nothing in CI reads. `strip -S` removes line tables too, so 79% is an upper bound
on what this setting recovers, not a promise.

**The trap:** this variable name begins with `CARGO`, so rust-cache hashes it
into the cache key. Setting it in some cache-bearing workflows and not others
does not produce a warning or a failure — it silently gives those workflows a
different key, which is how the repository ended up 37% over budget in the first
place. `scripts/check-cargo-profile-env-sync.sh` runs in `fmt` and fails if the
cargo-visible workflow env is not byte-identical across all of them. If you add
another `CARGO_*`/`RUST*` variable, add it everywhere or expect a red `fmt`.

Four entries are deliberately reduced to get headroom (SMA-618 PR 4, SMA-849,
SMA-1027). `test (macos-latest, 1.95)` and `test (ubuntu-latest, 1.95)` have no
cache: the `if:` on the cache step of `test` permits only the `stable` legs and
`windows-latest`. Neither leg is a required check. `temporal-it` drops its
workspace target with `cache-targets: "false"`, because it is signal-only,
non-required and path-filtered, so few runs wrote or read its target cache. This
input removes only the workspace `target` directories. The entry still contains
`~/.cargo/registry`, `~/.cargo/git`, `~/.cargo/bin`, `.crates.toml` and
`.crates2.json` (`cache-bin` is `true` by default). `msrv / verify` also drops its
workspace target in this way (SMA-849). That job is required, and it compiles the
workspace without a target cache on each run.
**When you examine the budget, measure the peak with all entries present.**
`temporal-it` has a path filter, so an inventory can be without its entry.
`sbom` never saves an entry. SMA-618 also counted `sbom` here and measured a
difference of 0.57 GiB.

The present value is `prefix-key: v2` (SMA-1027). The `v1-` entries contained old
builds from partial matches, and an exact match on such an entry keeps it. The
new value makes all of them unreachable. SMA-618 set `v1` to make its
generation easy to find. The change of the debug info had already made each `v0-`
entry unreachable. `prefix-key` **replaces the default `v0-rust`
string in full**, so keys read `v2-<job>-<os>-<arch>-...`, not `v2-rust-...`.
The keys of `test` also have the toolchain, for example
`v2-stable-test-Windows_NT-x64-...`.

`trybuild_ui` runs on **Linux stable only** (SMA-1027; SMA-618 also ran it on
macOS stable). The `1.95` legs skip it because the `.stderr` snapshots pin rustc
diagnostic text byte-for-byte, and that text drifts across releases. The macOS
and Windows stable legs skip it for cache budget. rust-cache preserves
`target/tests/trybuild`, which SMA-618 measured as 1.69 GiB on the Windows entry.
The snapshots are byte-identical on all three systems, so macOS and Windows give
no different signal. The selector is a matrix expression, and its obvious form is
a trap: `${{ cond && '' || '--skip …' }}` always gives the skip, because the empty
string is falsy in GitHub expressions. Keep the non-empty value in the true
branch.

**Realised saving: 16.5% of total cache bytes**, not the 60-75% projected —
14-29% on the `test` legs, 8-11% on the smaller build jobs, and exactly 0% on
`clippy`, `docs` and `doc-coverage`, which are metadata-mode builds whose
`.rmeta` output carries no debug info. Sharing is the only lever that reaches
those three: `clippy` and `docs` now share one entry under
`shared-key: metadata`. `clippy` is the writer (`--all-targets` makes its graph a
superset) and `docs` carries a literal `save-if: false`. **Exactly one site may
save a given `shared-key`** — rust-cache never overwrites an existing key, so a
second writer that finishes first can install a thinner cache that is then never
replaced. `scripts/check-cargo-profile-env-sync.sh` asserts this, and that the
sites sharing a key declare the same `cache-targets`/`cache-directories`, since
the cached path list is part of the cache version.

## MSRV checks (SMA-849)

CI examines the MSRV in three places:

- The `test (…, 1.95)` legs compile and test the workspace. They are signals.
- The `fmt` job runs `scripts/check-msrv-sync-selftest.sh` and then `scripts/check-msrv-sync.sh`.
- The `verify` job of `msrv.yml` runs `cargo check` for the full workspace. It is a required check.

**The toolchain override.** `dtolnay/rust-toolchain` installs the matrix toolchain and calls `rustup default`. The file `rust-toolchain.toml` has `channel = "stable"`, and it has priority over that default. Thus each `1.94` leg ran stable.

Each MSRV leg now writes `RUSTUP_TOOLCHAIN` to `GITHUB_ENV`. This variable has priority over the file. The next step prints `rustc --version` and fails if the version is wrong. Do not move the variable to a job `env:`, because `check-cargo-profile-env-sync.sh` rejects it.

**Old observations.** Some comments and documents report a dated observation on a `1.94` leg. Each observation from before this change came from stable. It does not show the behaviour of Rust 1.94.

**The two versions.** The matrix value `1.95` is a channel, so it installs the highest 1.95 patch release. `verify` uses exactly 1.95.0. A leg thus cannot show a dependency that needs a later patch release, but `verify` can.

**The sync check.** It compares the matrix value in `ci.yml` with `rust-version` in the root `Cargo.toml`. It does not read the Dockerfile or the documents.

**The required check.** The command is:

```bash
cargo msrv --path crates/paigasus-helikon-core verify -- \
  cargo check --workspace --all-features --locked
```

This command does not compile tests or examples. Only the `test` legs compile them on the MSRV.

`.github/rulesets/main-protection-checks.json` lists the context `verify`, which is the job name. GitHub requires it only after a maintainer runs `scripts/apply-repo-config.sh`. `msrv.yml` must never get a path filter, because a required check that does not report blocks the PR.

**The tool.** `msrv.yml` pins `cargo-msrv@0.19.6`, and a person must bump this pin. The upstream release file for 0.19.6 contains a build that reports itself as `0.20.0-beta.4`. This version in the CI log is expected.

If a release PR has a red `verify`, read "A release PR with a red msrv check" in `docs/runbooks/release-ascend.md`.

## mdBook sync check (SMA-545)

`scripts/check-book-sync.sh` compares the public mdBook and the root `README.md` with the workspace. The `fmt` job runs it after `scripts/check-book-sync-selftest.sh`. The self-test builds a fixture tree and proves that the check fails on each form of drift. The check scans every `docs/book/src/**/*.md` page and `README.md`. It prints one line for each finding, in the form `[<rule>] <file>:<line>: <problem> — <fix>`. It exits 1 when it finds anything. It has four rules.

**Rule A: no Helikon version pin.** No line may give a version for a `paigasus-helikon*` crate. The rule finds a TOML pin (`paigasus-helikon = "0.14"`), a commented pin, a `[dependencies.paigasus-helikon]` table header, `cargo add paigasus-helikon@0.14`, and `--version` on a `cargo install` or `cargo add` line that names a `paigasus-helikon*` crate, and the dotted key `paigasus-helikon.version = "0.14"`. A pin such as `@=0.14`, `@^0.14` or `@~0.14` is also a finding. A `--version` flag for a third-party crate is not a finding. It reads every line, inside and outside code fences. To fix a finding, use `cargo add <crate>` and write no version.

**Rule B: feature lists are complete.** Each public facade feature must appear in each guarded list. A feature is public when its name does not start with `_`. An alias is not required, but its target must appear. The script finds an alias in this way: a public feature whose value list equals the value list of an earlier public feature in `[features]`. An empty list `[]` is never an alias. The guarded lists are:

- `docs/book/src/getting-started/workspace-layout.md`, heading `## The facade` (table).
- `docs/book/src/reference/crates.md`, heading `## Facade feature → re-export map` (table).
- `crates/paigasus-helikon/README.md`, heading `## Install` (table).
- `docs/book/src/introduction.md`, heading `## What's here` (prose).
- `README.md`, heading `## Install` (prose).

The extra-row check applies only to the three table lists, not to the two prose sections. A row is extra when none of its backticked tokens is a public feature (aliases included). A row that names only `default` or a feature that starts with `_` is extra. To fix a finding, add the missing row, or remove the extra row.

**Rule C: crate lists are complete.** Each crate under `crates/` must appear in each guarded list, and each item must name an existing crate. The check reads the `name` key of the `[package]` table only. The guarded lists are:

- `docs/book/src/reference/crates.md`, heading `## Crate table`.
- `docs/book/src/getting-started/workspace-layout.md`, heading `## Published crates`.
- `docs/book/src/reference/api-docs.md`, heading `## Published crates`.

To fix a finding, add or remove the item. A renamed heading is also a finding. Rename the heading in the script and in this runbook at the same time.

**Rule D: no count in prose.** A prose line must not give a count of crates, adapters, providers, backends, runtimes or members. The rule finds a number or number word (two to ninety-nine), up to one more word, and then one of those nouns. It reads only lines outside code fences. There is no suppression marker. To fix a finding, reword the sentence so it gives no count.

**Other findings.** The check reports three more kinds of finding:

- `[D] <file>:<line>: unclosed code fence`. The fix is to close the fence.
- A guarded file is missing (`the guarded file is missing`). Restore the file, or update `scripts/check-book-sync.sh`.
- The book is vacuous: `introduction.md` is missing, or the book has fewer than 10 pages. The finding has the tag `[A]`. Run the check from the repository root, or restore the pages.

**Known gaps.** The check does not find these forms:

- Rule A: a multi-line inline TOML table.
- Rule D: "both", "the other two" and "all four".
- Rule D: a count that a line break splits.
- Rule D: a count in inline code, for example `` `21` crates ``.
- Rule D also flags a number before a listed noun that is not a count, for example "edition 2024 crates". Reword the sentence.
- Rules B and C check presence only. A duplicate item is not a finding.

Some lists have no guard. The root `README.md` crate list uses bold short forms that no exact rule matches. The per-provider sections of `model-providers.md` and the runtime table in `runtimes.md` stay unguarded. A new provider or runtime needs its own section, which a reviewer sees.

## ready_now sync check (SMA-1000)

Two crates each hold a private copy of the helper `poll_ready_now`:

- `crates/paigasus-helikon-core/src/ready_now.rs`
- `crates/paigasus-helikon-runtime-tokio/src/ready_now.rs`

A shared item would add public API to `paigasus-helikon-core`. A cross-crate `include_str!` breaks `cargo publish`. Thus the code is copied, and `scripts/check-ready-now-sync.sh` compares the copies. The `fmt` job runs it after `scripts/check-ready-now-sync-selftest.sh`.

**The rule.** The header is the block of `//!` lines at the start of the file. The check ignores only the header. All other bytes must be the same. This is stricter than `scripts/check-native-schema-sync.sh`, which ignores each `//!` line.

**The repair.** Each failure has its own error:

- `the ready_now copies differ`: copy the change to the other crate. The line numbers in the diff count from the end of the header.
- `cannot read <file>`: restore the file. If you moved or removed a copy, update or remove the check.
- `no fn poll_ready_now in <file>`: restore the function. If you renamed it, update the script. This rule prevents a pass on two empty files.

The check names the two files. It does not find a third copy.

## Repo config drift check (SMA-1026)

`scripts/apply-repo-config.sh` sends a full `PUT` for each file in `.github/rulesets/`. A `PUT` can remove a live item that the file does not declare. On 2026-12-25, `main-protection-reviews` had two such parameters. Thus the script compares each file with the live ruleset of the same name before its first write. The comparison program is `scripts/ruleset-drift.jq`.

`sh scripts/apply-repo-config.sh --check` compares only and writes nothing. The comparison needs a token with write access to the rulesets, so CI does not run it. The `fmt` job runs `scripts/apply-repo-config-selftest.sh`, which uses a stub `gh` and does not connect to GitHub.

The script prints one line for each difference. `UNDECLARED` is a field, parameter or rule that only the live ruleset has. Without a flag, the script then stops and writes nothing. `CHANGED` is each other difference, such as a different value, or a required check or bypass actor on one side only. The script prints it and continues. The write removes a live-only array entry, so read the `CHANGED` lines before you apply.

**Known limit.** A new live-only field inside an entry of an array without a key (such as `required_reviewers`) is printed as "changed" and does not stop the script.

**If the script stops because of an `UNDECLARED` item**, do one of these:

1. To keep the item, declare it in the ruleset file in `.github/rulesets/`.
2. To remove the item, run the script with `--allow-removals`.
3. If GitHub documents a top-level field as read-only, add it to `server_fields` in `scripts/ruleset-drift.jq`.

**Recovery, if a run removed or changed an item that you need.** Get the earlier state from one of these sources:

- The output that you saved before the run. Before a run that changes a protection, save the output of `gh api repos/{owner}/{repo}/rulesets/{id}` for each ruleset.
- The ruleset history of GitHub: `gh api repos/{owner}/{repo}/rulesets/{id}/history` lists the versions. `gh api repos/{owner}/{repo}/rulesets/{id}/history/{version_id}` shows one version.

Put the item back into the ruleset file, then run the script again. The ruleset history does not contain the merge settings or the `release` environment.

## protoc and protox

**The workspace compiles its `.proto` files with `protox`, not with a system `protoc`** (SMA-623). Only two build scripts in the dependency graph compile `.proto` files: `temporalio-protos` (through `tonic-prost-build`) and `prost-wkt-types` (through `prost-build`). The root `Cargo.toml` enables `vendored-protox` on `temporalio-client`. The feature goes through `temporalio-common` to `temporalio-protos`, which also enables it on `prost-wkt-types`. Both build scripts then call `protox::compile` and `skip_protoc_run()`. `temporalio-sdk` and `temporalio-sdk-core` do not forward the feature, so it must stay on `temporalio-client` or `temporalio-common`. SMA-623 measured the change: the generated Rust code is byte-identical to the `protoc` output (the order of the `impl` blocks in `temporalio-common`'s `payload_visitor_impl.rs` changes between any two builds, because that build script iterates a `HashSet`), and the cache cost is about 10.4 MB compressed per cache entry that compiles `runtime-temporal`. The full measurements are in `docs/superpowers/specs/2026-09-25-sma-623-vendored-protox-design.md`.

**Two guards in `ci.yml` stop a silent return to `protoc`.** Guard 1 is a step in `build-no-default-features`: `cargo tree -p paigasus-helikon-runtime-temporal -e features -i prost-wkt-types` must show `feature "vendored-protox"`. It only resolves the graph, so it does not depend on the cache or on the runner image. Guard 2 is the workflow-level `PROTOC: /nonexistent/protoc-see-SMA-623`. prost-build reads `PROTOC` before `PATH`, so any build script that calls `protoc` fails with "Could not find `protoc`" instead of using a `protoc` that a runner image ships. Guard 2 also catches a **new** dependency that calls `protoc`, which Guard 1 cannot see. Guard 2 fires only when a build script runs: the Temporal build scripts do not emit `rerun-if-env-changed=PROTOC`, so a cached build unit does not run again. The name has no `CARGO_`/`RUST` prefix, so it is not part of the rust-cache key.

**After SMA-687, no workflow installs `protoc`.** SMA-458 built `.github/actions/setup-protoc`, a repo-local action that installed a pinned, checksum-verified protoc 35.1. SMA-623 made it unnecessary for every job except `release-plz`. `release-plz` kept it because `cargo-semver-checks` builds the published baseline, and `paigasus-helikon-runtime-temporal` 0.5.0 had no `vendored-protox`. SMA-687 deleted the action and the `PROTOC_VERSION` pin after release-plz published `runtime-temporal` 0.5.1 and the facade 0.6.3 with the feature. Commit `0d5e80be0bcc2d5854829831e8ecf1f9c1eaf8ed` contains the action.

**Recovery, if `protox` cannot compile a future Temporal proto** (for example, protobuf editions): remove `"vendored-protox"` from `temporalio-client` in the root `Cargo.toml`, remove both guards from `ci.yml`, and add the `setup-protoc` step again at the sites that compile `runtime-temporal` (`ci.yml` `clippy`, `test`, `docs`, `doc-coverage`, and `integration.yml` `temporal-it`). Restore the action from the git history: `git checkout 0d5e80be0bcc2d5854829831e8ecf1f9c1eaf8ed -- .github/actions/setup-protoc`. Also add the step to `release-plz.yml` again, because without `vendored-protox`, `cargo publish --verify` and the semver check need `protoc`. Do not use `arduino/setup-protoc` instead: its `version` input defaults to `23.x`, not to the latest release. To bump the restored pin, read this section at that commit. If a published baseline fails in `protox` (for example, after a semver-compatible `temporalio-protos` release), restoring `protoc` does not help, because the baseline enables `vendored-protox`. Then set `semver_check = false` for `paigasus-helikon-runtime-temporal` and `paigasus-helikon` in `release-plz.toml` until a release without the feature is the baseline. Downstream users who hit the same problem can pin `cargo update -p temporalio-protos --precise 0.9.0`.

## pr-title.yml

`.github/workflows/pr-title.yml` (SMA-335) runs `amannn/action-semantic-pull-request` on `pull_request` to gate the PR title — the squashed commit on `main`. The only permission is `pull-requests: read`. Concurrency keys on `github.event.pull_request.number`, so that a new run cancels only older runs for the same PR.

**The trigger was `pull_request_target` until SMA-888.** On 2026-12-04, GitHub started to block `pull_request_target` on public repositories by default. Every `pr-title` run then ended in `startup_failure`, with the annotation "GitHub restricts `pull_request_target` on public repositories by default". The `main-protection-checks` ruleset requires `pr-title`, and `gh pr merge --admin` does not skip a ruleset check, so no PR could merge. SMA-335 chose `pull_request_target` so that fork PRs could write commit statuses. The action writes a status only when `wip` is set, and this workflow does not set it, so `statuses: write` was not necessary. Two effects of `pull_request`: the workflow file and its `scopes:` list now come from the PR branch, not from `main`, so a PR that adds a scope can use it in its own title. A PR can also edit `pr-title.yml` and so change its own title check; code-owner review is the control for that. Do not change the trigger back to `pull_request_target`. Dependabot PRs are exempt from the title check via `ignoreLabels: [area:deps]` — their auto-generated `Bump …` titles capitalize the subject and can't be reconfigured, so they'd otherwise block every dependency PR; the ignore label makes the check **pass** for them (not skip-and-block, which would leave the required context unreported and still block). Don't remove it.

## markdownlint pinning

**`markdownlint-cli2` is pinned by `package-lock.json`, not by a GitHub Action.** `DavidAnson/markdownlint-cli2-action` was rejected because the action version *is* the linter version, and markdownlint ships new rules in **minor** releases — which Dependabot's `github-actions` group takes. A routine grouped `chore(deps)` PR could therefore redden a *required* gate for reasons nobody chose, and the `branch-names` ruleset blocks humans pushing to `dependabot/**`, so it could not be fixed in place. `npm` is not a configured Dependabot ecosystem, so this joins the repo's hand-bumped pins alongside `TEMPORAL_CLI_VERSION` in `integration.yml` and `NIGHTLY_TOOLCHAIN` in `ci.yml`. **Two of this tool's failure modes report success:** an invalid rule-option value (e.g. `MD060: { style: "consistent" }`) silently disables that rule, and the gated file set can silently collapse or narrow to a subtree. `scripts/check-markdownlint-config.sh` runs as a step in the job and asserts: that several independently-probed gated areas (a deep book path, a crate README location, and the repo root) are each actually linted; that an explicitly excluded area is not; that the configured MD060 rule value is in force; and that rules which are only on by virtue of `"default": true` (not explicitly configured) are still firing, so a `"default": false` regression is caught even though it changes no file's membership. Do not fold it into the lint step; it must be able to fail independently.

## Supply chain: audit, deny, sbom

Supply-chain workflows (`.github/workflows/audit.yml`, `deny.yml`, `sbom.yml`) are separate from `ci.yml` because they have independent triggers and failure semantics. Required status checks added in SMA-306: `audit`, `deny` (declared in `.github/rulesets/main-protection-checks.json` alongside the CI gates). Both `audit.yml` and `deny.yml` run on **push to `main`, PRs, a daily cron, and `workflow_dispatch`** — the cron and the manual trigger were aligned in SMA-479 so that `main` is re-evaluated daily at exactly PR severity.

**The two jobs in `audit.yml` have deliberately different roles, and only one of them is a verdict.** The `audit` job runs `cargo audit --deny warnings` on *every* event — it is the same job definition that gates PRs, un-gated in SMA-479 precisely so the daily and PR severities cannot drift apart. Do not re-add an event filter to it, and do not copy its command into a second step somewhere: one command, in one place, is the whole point. The `scheduled-audit` job runs `rustsec/audit-check` for its auto-issue-filing behaviour (the only place in the repo where a wrapper action is preferred over direct tool invocation) — and **its green status means nothing at any severity**. The action routes `schedule` events to a `reportIssues()` code path that files issues and returns without ever failing, including for critical vulnerabilities; it also files nothing at all for yanked crates, and never re-files an advisory whose issue has been closed. Read the *run* conclusion, never `scheduled-audit`'s job status. Correspondingly, do **not** widen its `if:` to include `workflow_dispatch` — a non-schedule event routes the action to `reportCheck()`, which needs `checks: write` that the job does not grant, and 403s.

Both workflows key their concurrency group on `github.event_name` as well as `github.ref`. This is load-bearing, not decoration: `schedule`, `workflow_dispatch`, and `push` to `main` all resolve `github.ref` to `refs/heads/main`, so a shared group with `cancel-in-progress: false` lets a queued cron run sit *pending* until the next merge cancels it — silently discarding the day's only strict evaluation of `main`. Do not simplify the key back.

Reading the daily signal: **green means the strict `audit` job passed; red means some job in the workflow failed and needs triage; absent or `cancelled` means unverified.** Red is *not* a synonym for "advisory present" — the run also goes red when the advisory-DB or crates.io fetch hits a network failure, and when `scheduled-audit` itself fails (e.g. the GitHub API rejecting an issue write) even though `audit` passed. So check *which job* failed before concluding anything, then reproduce with `cargo audit --deny warnings` on a clean checkout. Scheduled runs are also best-effort — GitHub can delay or drop them under load and disables them entirely after 60 days of repository inactivity — so a missing row is not a passing row, and no upper bound on staleness can actually be guaranteed.

To read the verdict against a commit, use the **Checks API**, not the legacy commit-status API: `gh api repos/SMK1085/paigasus-helikon/commits/main/check-runs --jq '.check_runs[] | select(.name=="audit" or .name=="deny") | {name, status, conclusion}'`. GitHub Actions publishes *check runs*; `/commits/{ref}/status` returns only legacy statuses and on this repo reports just `CodeRabbit` — so it renders a confident `state: success` that contains no audit verdict whatsoever. Reading it would reproduce exactly the bug this section exists to prevent. The `deny` job additionally runs `scripts/check-advisory-ignore-sync.sh`, which asserts that the `[advisories].ignore` lists in `.cargo/audit.toml` and `deny.toml` have not drifted apart — they are policy-mirrored, and both are now evaluated daily against the same database.

The SBOM workflow invokes `cargo cyclonedx --manifest-path crates/paigasus-helikon/Cargo.toml --format json --spec-version 1.5 --all-features`. cargo-cyclonedx 0.5.x has no `-p` flag (must target via `--manifest-path`) and defaults to `--spec-version 1.3`, so 1.5 is pinned explicitly. With `--all-features` the facade's dep graph equals the workspace's dep graph, so one SBOM covers everything. The workflow's `find crates/paigasus-helikon -maxdepth 1 -name '*.cdx.json'` picks the facade's SBOM specifically — cargo-cyclonedx 0.5 walks the workspace and emits one SBOM under each member directory regardless of which member you point at, so scoping the find pattern matters.

`deny.toml` declares `version = 2` under both `[advisories]` and `[licenses]` — v1 fields (`vulnerability`, `unmaintained`, `unsound`, `copyleft`, etc.) are removed in modern cargo-deny and adding them will fail with a schema error. The license allowlist includes `Unicode-3.0` in addition to the ticket-prescribed `Unicode-DFS-2016` because `unicode-ident ≥ 1.0.13` (pulled transitively by `serde_derive`) relicensed in 2024. cargo-deny's advisory DB lives at `~/.cargo/advisory-dbs` (plural) per `deny.toml`'s `db-path`; cargo-audit's DB is at `~/.cargo/advisory-db` (singular) — each tool caches its own, and the CI cache directories are scoped per-workflow.

Dependabot is configured for `cargo` + `github-actions` ecosystems, weekly Monday 06:00 UTC (aligned with the daily audit cron), with grouped updates. For `cargo`, the dependency families `temporalio`, `tokio-stack`, `tracing-otel` and `serde-stack` each have their own group, which takes every update type. For all other crates, major bumps go into `rust-major` and patch + minor bumps into `rust-minor-patch`. For `github-actions`, one `gh-actions` group takes every update type, majors included.

## Actions cache budget

GitHub's Actions cache limit is **10 GB per repository by default**. It is a
default, not a hard ceiling: enterprise owners, organization owners and
repository administrators can raise it — user-owned repositories up to 10 TB —
at additional storage cost beyond 10 GB. SMA-618 chose to fit inside the default
rather than pay for headroom; that was a decision, and it can be revisited.

The unit matters, because every figure here is in GiB. GitHub documents "10
GB", but the **enforced threshold is 10 GiB** (10,737,418,240 bytes), not 10
decimal GB (which would be 9.31 GiB). Measured, not assumed: during SMA-618 an
inventory of **9.97 GiB persisted stably** once eviction had settled. That is
10.70 decimal GB, so a decimal limit would have kept evicting down to 9.31 GiB.
It stopped at 9.97. Read every total below as GiB against a 10 GiB ceiling.
Going over it is not an error anywhere in the UI or API — it is silent LRU
eviction, one entry at a time, with no warning and no red gate. SMA-618 found
this repository sitting **37% over the limit**, which meant a different CI leg
started cold on essentially every run; SMA-618 records a cold `test
(windows-latest, stable)` run costing 42m40s — the true cost of a cold run of
that leg, against an earlier, incomplete cold measurement of 34m09s from a run
that aborted early at a failing test before it ever reached the later
binaries. Full derivation, the two-cause breakdown, and the size-reduction
work reserved for the follow-up PR live in
`docs/superpowers/specs/2026-09-06-sma-618-actions-cache-budget-design.md`.

SMA-618 found two independent causes of the overage. First, every `Swatinem/rust-cache` site
used the default `save-if: true`, so every PR job saved its own entry scoped to
`refs/pull/N/merge` — read a handful of times, then dead, but evicting `main`'s
entries while it lived. Second, `main`'s own footprint — 15 entries across five
workflows — exceeded 10 GB by itself, independent of any PR activity; that half
was out of scope for SMA-618 PR 1. (That 15-entry count
itself carries a caveat: `sessions-it` and `temporal-it` gate their cache steps
behind path filters, so it holds only on a push that touches both `ci.yml` and
`integration.yml` — most `main` pushes saw 13. See "Actions cache budget"
below.) SMA-618 PR 1 fixed the first cause and added the guards below.

**PR jobs restore but no longer save.** There are twelve `Swatinem/rust-cache`
sites in seven workflows (`ci.yml`, `msrv.yml`, `bench.yml`, `audit.yml`,
`deny.yml`, `integration.yml`, `sbom.yml`). Ten sites have `save-if: ${{
github.ref == 'refs/heads/main' }}`. Two sites have a literal `save-if: false`:
`docs` in `ci.yml`, which reads the entry that `clippy` writes, and `sbom.yml`
(SMA-1027). `sbom.yml` runs only on `paigasus-helikon-v*` tag pushes, so it never
saves. `save-if` gates only the save (post) step of the action. The restore step
has no condition, so a `refs/pull/N/merge` run can still read an entry that
`main` wrote. It does not write an entry that competes with the entries of
`main`.

**`audit` and `deny` cache no target directory.** Neither job compiles the
workspace — `audit` runs `cargo audit` and `deny` runs `cargo deny check`
against the dependency graph and lockfile — so caching `target/` for either was
pure waste against a fixed budget. Both gained `cache-targets: "false"` on
their `Swatinem/rust-cache` step and keep only their `cache-directories`
advisory-DB entry: `~/.cargo/advisory-db` (singular) for `audit`,
`~/.cargo/advisory-dbs` (plural) for `deny` — genuinely different paths, one
per tool, as already noted above under "Supply chain: audit, deny, sbom".

**The cargo-visible environment must stay identical across every cache-bearing
workflow.** `rust-cache` hashes every environment variable whose name begins
`CARGO`, `CC`, `CFLAGS`, `CXX`, `CMAKE`, or `RUST` into its cache key (verified
in `Swatinem/rust-cache`'s `src/config.ts` at the pinned SHA). Two jobs meant to
share one entry only do so while every such variable agrees byte-for-byte;
drift silently splits a shared entry into two and pushes the repository back
over the 10 GB limit with nothing going red. `scripts/check-cargo-profile-env-sync.sh`
is the guard: it asserts that every workflow containing a `Swatinem/rust-cache`
step declares an identical set of workflow-level `env:` entries matching those
prefixes, rejects job-level env with those prefixes in a cache-bearing
workflow, and rejects env declared on a `rust-cache` step itself. It runs as a
step in `ci.yml`'s `fmt` job, with a self-test at
`scripts/check-cargo-profile-env-sync-selftest.sh` pinning its line-oriented
parsing contract. Fixing this guard's own prerequisite surfaced real
pre-existing drift: `msrv.yml` and `bench.yml` had no workflow-level `env:`
block at all, so they now carry `CARGO_TERM_COLOR: always` like every other
cache-bearing workflow. That addition is itself cache-key-invalidating —
`CARGO_TERM_COLOR` is one of the hashed prefixes, so adding it where it was
previously absent changes the key exactly as removing a cached path does (see
`cache-targets: false` below) — so `msrv.yml`'s `verify` and `bench.yml`'s
`bench` entries are each orphaned once and run cold once under SMA-618 PR 1, the
same cost as `audit` and `deny`.

**A second `fmt` step runs `scripts/check-release-gaps-selftest.sh` (SMA-745).** The self-test runs `scripts/check-release-gaps.sh` with fake `curl` and `gh` commands. It also checks that `release-plz.yml` keeps `permission-workflows: write`, `environment: release`, `id: release` and the gap report step. No PR runs `release-plz.yml`. These checks are the only protection before the merge.

**Two more `fmt` steps run the breaking-cascade guard (SMA-838).** `scripts/check-breaking-cascade-selftest.sh` checks the guard against fake metadata. `scripts/check-breaking-cascade.sh` then runs on the real workspace. The `fmt` checkout uses `fetch-depth: 2` so the guard can read the base versions at `HEAD^1`. On a push event the guard prints a notice and exits 0. For the rule and the repair steps, read "A breaking change in a crate with dependents" in `docs/runbooks/release-ascend.md`.

**`cache-budget.yml` is the daily monitor.** It runs on a `schedule` (06:43
UTC daily) plus `workflow_dispatch`, never on `push` or `pull_request`, and it
warns, it never fails — a budget drifting toward the limit is something to fix
deliberately, not something to block a merge on. It reads the Actions cache
**list** endpoint — `gh api repos/SMK1085/paigasus-helikon/actions/caches` —
and never the `actions/cache/usage` summary endpoint: SMA-618 measured the
latter reporting `active_caches_count: 4` against a **list** response that
returned six rows, with the byte totals agreeing between the two, so the count
field is unreliable and the list is the only source of truth. The step prints a
full inventory to the job summary and emits a GitHub `::warning::` once the
total crosses 8.5 GiB, chosen to leave headroom before eviction actually
starts. The `gh api` call is guarded rather than a bare assignment under
`set -e`, so a transient failure (rate limit, a denied `actions: read`, a
network blip) degrades to a warning instead of reddening the run. This
workflow is deliberately **not** a job inside `audit.yml`, even though
`audit.yml` already runs a daily cron against `main` — CLAUDE.md instructs
readers to take the `audit` workflow's *run* conclusion as the supply-chain
verdict, and an unrelated job failing inside that workflow would turn a green
audit run red for a reason with nothing to do with supply chain, corrupting
exactly the signal that document tells people to trust.

**Measurement procedure**, for anyone re-checking the budget by hand:

```bash
gh api repos/SMK1085/paigasus-helikon/actions/caches --paginate \
  --jq '.actions_caches[] | "\(.size_in_bytes) \(.ref) \(.key)"'
```

Live on 2026-09-06, mid-way through this work, the repository measured **10.08
GiB across 7 entries** — still over the 10 GB limit, because the stale
PR-scoped entries from before this fix had not yet aged out and `main`'s own
15-entry footprint (Cause 2, above) was not changed by SMA-618 PR 1.

**One workflow deletes entries, but only replaced ones.** `cache-prune.yml`
(SMA-1027) deletes replaced entries of `main`. See "Growth at each release"
below.

**Purging every cache entry** requires `actions: write`. No workflow in this
repository does a full purge. It is a developer-machine operation, run with
a personal access token carrying that scope; the workflow `GITHUB_TOKEN` is
never involved:

```bash
gh api --paginate repos/SMK1085/paigasus-helikon/actions/caches \
  --jq '.actions_caches[].id' \
| xargs -I{} gh api --method DELETE \
    repos/SMK1085/paigasus-helikon/actions/caches/{}
```

At the time of SMA-618, this was **not a one-time operation**. A PR based on
the earlier `main` ran the *old* workflow definitions — the ones without `save-if` — on its next
push, and wrote `refs/pull/N/merge` entries until a rebase onto a `main` with
the fix. Before you trust a new measurement, examine the list for entries of
other refs.

### Growth at each release (SMA-1027)

**Symptom.** On 2026-12-25, after release PR #533, the cache held 11.05 GB
(10.29 GiB) in 9 entries. The entries `metadata`, `audit`, `deny` and
`sessions-it` were gone. No check failed.

**Cause.** `rust-cache` puts a hash of `Cargo.lock`, without the workspace
members, into the key. A release updates third-party crates, so the key changes.
The restore step then finds no exact match and restores an older entry with the
same environment hash. It removes only artifacts that are older than one week. The
save step keeps each artifact whose crate name is in the dependency graph, and it
does not compare versions. Thus the new entry holds the old and the new builds of
a crate.

**Sizes.** A new stable `rustc` on 2026-12-24 made all stable legs start with no
cache. That gave sizes without old files. The sizes are in GiB.

| Entry | Cold save | Later size |
| --- | --- | --- |
| `test` Linux, stable | 1.62 | 2.18, after two lockfile changes |
| `test` macOS, stable | 1.64 | 2.33, after two lockfile changes |
| `doc-coverage` | 0.95 | 1.18, after two lockfile changes |
| `test` Windows, stable | 0.86 | 0.93, after one change; the older generation had 1.92 |
| `test` Linux, 1.95 | 0.93 | 1.48 |
| `test` Windows, 1.95 | 0.88 | 1.42 |

A full set at cold sizes is about 8.85 GiB, which is above the 8.5 GiB warning
level. Thus a stop of the growth is necessary, but it is not sufficient.

**Decision.** Sven selected option A on 2026-12-25, because it adds the least
time.

| Option | Full set (projection) | Cost |
| --- | --- | --- |
| **A. No cache for Linux 1.95, no `trybuild_ui` on macOS (selected)** | about 7.2 GiB | Linux 1.95 takes about 3 minutes longer |
| B. No cache for Linux 1.95 and Windows 1.95 | about 7.05 GiB | Windows 1.95 takes about 10 minutes longer |
| C. No cache for `doc-coverage` | about 7.9 GiB | A required check takes 4 to 6 minutes longer |

The 7.2 GiB was the projection before the merge. The measured full set is
7.14 GiB. See "Measured after the merge" below.

**The clean-build step.** Each job that saves `target` has `id: rust-cache` on its
cache step, and this step directly after it: `clippy`, `test`,
`build-no-default-features`, `doc-coverage` and `sessions-it` in `ci.yml`, and
`bench.yml`.

```yaml
      - name: Drop a partly matching target before main saves it
        if: github.ref == 'refs/heads/main' && steps.rust-cache.outputs.cache-hit != 'true'
        shell: bash
        run: rm -rf target
```

`cache-hit` is `true` only for an exact match. Thus, after a restore, the step
deletes `target` only when `main` has no exact match. Where the cache step is
skipped, no `target` exists. Pull requests keep their partial matches. The cost is that a
`main` run with a new key builds cold, and that run blocks no pull request. A new
key is frequent: of 9 logged `main` runs from 23 to 25 December 2026, 4 had a new
lockfile hash, and one more had a new stable toolchain.
The design has the measured times
(`docs/superpowers/specs/2026-12-25-sma-1027-actions-cache-size-design.md`).

**The removal of replaced entries.** `cache-prune.yml` runs
`scripts/prune-actions-cache.sh`. It starts when a `ci` run on `main` completes,
or by `workflow_dispatch`. For a `workflow_run` event, the job runs only if the
`ci` run was a `push` in this repository. It has `actions: write` and
`contents: read`, it checks out the default branch, and it runs no code from a
pull request. One run is active at a time, and a new run does not cancel it.

The rule:

- It examines only entries of `refs/heads/main`.
- The key must have the form `v<n>-<name>-<8 hex>-<8 hex>`. The two hashes are the
  environment hash and the lockfile hash.
- A group is the key without the two hashes. The entry with the newest
  `created_at` stays. For the same time, the entry with the highest ID stays. The
  script deletes the others by ID.
- It never deletes entries of other refs, or keys with a different form, for
  example npm keys.

The `test` cache step has `key: ${{ matrix.toolchain }}`, so the two Windows
toolchains are in different groups. The rule ignores the environment hash, so it
also removes the old generation after a new stable `rustc`. The script gives a
`::warning::` line for a `v<n>-` key of `main` with a different form, because a
`rust-cache` update can change the form. A failed list call or a failed deletion
gives a warning, and the run stays green. A 404 on a deletion counts as deleted.
`scripts/prune-actions-cache-selftest.sh` tests the rule with a fake `gh`, and the
`fmt` job runs it. To see the deletions without doing them:

```bash
GITHUB_REPOSITORY=SMK1085/paigasus-helikon bash scripts/prune-actions-cache.sh --dry-run
```

A dry run on a list with `v1-` keys puts the stable and 1.95 legs in one group,
because those keys have no toolchain part. The rule then shows the older
of these entries as a deletion. This is expected, because no `v2` job reads a
`v1-` entry.

**If the workflow does not start after a `ci` run on `main`,** use a last job in
`ci.yml` instead. That job needs `needs:` on the jobs that save a cache, a
condition with `!cancelled()` for a `push` on `main`, and `actions: write` on the
job only. Without `!cancelled()`, one failed job stops the prune. The
`workflow_run` trigger worked in each of the first three runs.

**Accepted limits.**

- Between the first save and the end of the `ci` run, old and new entries exist
  together. GitHub can remove entries in this time, also a small current entry
  such as `sessions-it`. The effect is one cold start of a short job.
- If a person runs an old `main` run again, its entry can become the newest one.
  The effect is one cold run.
- `doc-coverage` and the Windows 1.95 leg also hash the stable toolchain of the runner
  image. If GitHub uses two image versions at the same time, one replaces the
  entry of the other. The effect is some cold runs. To keep both would cost about
  1.8 GiB.
- A changed job name or MSRV leaves one old group with no newer entry. GitHub
  removes it after 7 days without use, or a person deletes it.

**The guard.** `scripts/check-cargo-profile-env-sync.sh` also checks the form of
each `rust-cache` site:

- Each `save-if` is the `main` expression or a literal `false`.
- A step that can save and that caches `target` has `id: rust-cache`, and the next
  step has the exact `if:`, `shell:` and `run:` text of the clean-build step. The
  check does not examine other keys of that step.
- All sites have the same `prefix-key`.
- The parser reads each `rust-cache` step.

**If the full set is not below 8.5 GiB,** the next step is to stop the cache for
Windows 1.95 (about 0.88 GiB). After that, Sven decides about `doc-coverage`.

#### Measured after the merge

Both measurements are from 2026-12-26. The first is the `main` run of PR #535,
which started with no `v2-` entry. The second is the `main` run of PR #537, a
release that changed `Cargo.lock`. The sizes are in GiB.

| Entry | First size | After the release | Change |
| --- | --- | --- | --- |
| `test` Linux, stable | 1.619 | 1.617 | -0.2% |
| `doc-coverage` | 0.952 | 0.953 | +0.1% |
| `test` Windows, 1.95 | 0.877 | 0.879 | +0.2% |
| `test` macOS, stable | 0.859 | 0.862 | +0.4% |
| `test` Windows, stable | 0.859 | 0.859 | 0.0% |
| `metadata` | 0.573 | 0.574 | +0.1% |
| `build-no-default-features` | 0.523 | 0.522 | -0.3% |
| `sessions-it` | 0.300 | 0.299 | 0.0% |
| **Total, with the small entries** | **7.14** (13 entries) | **7.01** (12 entries, no `deny`) | |

**The total was above 10 GiB during the release run.** The highest sampled total
was 10.93 GiB. The first sample above 10 GiB was about 10 minutes before
`cache-prune.yml` completed. GitHub removed most of the old entries, and also the
new `deny` entry (0.13 GiB), which the same release run had saved. This is the
first accepted limit above. With `deny`, the total is 7.14 GiB. The prune then
deleted the three old entries that remained.

The ticket asks for a total below 10 GiB directly after a release. On 2026-12-26,
Sven decided that this measurement applies after `cache-prune.yml` completes. A
higher total during the release run is accepted.

| Acceptance criterion | State |
| --- | --- |
| 1. After a full `main` run, these entries are present and the total is below 8.5 GiB: `metadata`, `stable-test` (Linux, macOS, Windows), `1.95-test` (Windows), `build-no-default-features`, `doc-coverage`, `sessions-it`, `verify`, `audit`, `deny`, `temporal-it` and npm. | Proven by the run of PR #535: 7.14 GiB |
| 2. After the next `main` run with a changed `Cargo.lock`, when `cache-prune.yml` is complete, the total is below 8.5 GiB. | Proven by the run of PR #537: 7.01 GiB |
| 3. After that run, each entry that contains `target` is within 5% of its first `v2` size. | Proven: the largest change is 0.4% |
| 4. One `cache-prune.yml` run that `workflow_run` started deleted at least one replaced entry. | Proven by run 51943496583: 3 deletions |
| 5. This section has the measured numbers and the decision. | Done |
| 6. `scripts/check-cargo-profile-env-sync.sh` passes. | The `fmt` job runs it |

A low total alone is not proof, because removed entries also make it low. Thus
criterion 1 also lists the entries.
