# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

The Paigasus AI SDK (codename **Helikon**, after Mt Helicon where Pegasus's hoof struck the Hippocrene spring). A Rust SDK for building AI agents. All crates live under the `paigasus-helikon-*` namespace.

The full architectural reference lives in Notion: ["Crate Reference"](https://www.notion.so/355830e8fbaa813c92e8c1aa9985fd3f). Linear project: `Paigasus Helikon` (issues prefixed `SMA-`).

## Common commands

```bash
cargo build --workspace                              # all workspace crates
cargo build --workspace --all-features               # facade with every optional crate
cargo run -p paigasus-helikon-cli --bin helikon
cargo run -p paigasus-helikon-cli --bin paigasus-helikon
```

To reproduce **every** CI gate locally (matches `.github/workflows/ci.yml` job-for-job):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 \
  bash scripts/check-doc-coverage.sh                 # requires: rustup toolchain install nightly-2026-05-01
npm ci                                               # once, or after package-lock.json changes
npx markdownlint-cli2                                # reads .markdownlint-cli2.jsonc
bash scripts/check-markdownlint-config.sh            # asserts that config is in force
bash scripts/check-cargo-profile-env-sync.sh         # cargo-visible workflow env is uniform
bash scripts/check-cargo-profile-env-sync-selftest.sh # …and its parser still parses (fmt runs both)
bash scripts/prune-actions-cache-selftest.sh          # the cache prune rule still deletes only replaced entries (fmt runs it)
bash scripts/check-release-gaps-selftest.sh            # release gap report + release-plz.yml guards (fmt runs it)
bash scripts/check-breaking-cascade-selftest.sh      # the cascade guard keeps its rule (fmt runs it)
bash scripts/check-breaking-cascade.sh                 # breaking bump needs breaking dependents (PR only; fmt runs it)
bash scripts/check-native-schema-sync.sh             # the two native_schema copies match (fmt runs it)
bash scripts/check-native-schema-sync-selftest.sh    # the sync check still fails on a difference (fmt runs it)
bash scripts/check-ready-now-sync.sh                 # the two private ready_now copies match (fmt runs it)
bash scripts/check-ready-now-sync-selftest.sh        # the ready_now check still fails on a difference (fmt runs it)
bash scripts/check-book-sync.sh                      # the mdBook matches the workspace (fmt runs it)
bash scripts/check-book-sync-selftest.sh             # the book check still fails on each drift form (fmt runs it)
bash scripts/check-msrv-sync.sh                      # the ci.yml MSRV legs match rust-version (fmt runs it)
bash scripts/check-msrv-sync-selftest.sh             # the MSRV sync check still fails on bad input (fmt runs it)
bash scripts/apply-repo-config-selftest.sh           # the repo config script still stops before an unsafe write (fmt runs it)
```

The full list lives in `CONTRIBUTING.md` (single source of truth for contributor policies).

## Workspace layout

The crates live under `crates/`. The facade `paigasus-helikon` re-exports `paigasus-helikon-core` unconditionally and the other sibling crates behind Cargo features.

Every crate carries a real implementation and publishes to crates.io; zero name-claim stubs remain (first published in SMA-385, last ascends in SMA-333). One standing exception: `paigasus-helikon-cli` publishes as a **binary** crate — its lib target is internal (`missing_docs` opted out), carries no stability guarantee, and exists only so `cargo install paigasus-helikon-cli` resolves. `paigasus-helikon-sessions-testkit` publishes as a normal library crate (SMA-805); the three session backends keep a path-only dev-dependency on it. Exact versions move every release — read each crate's `Cargo.toml`, don't trust numbers written here.

Workspace inheritance is **mandatory**: per-crate `Cargo.toml`s only set `name`, `description`, and any crate-specific bits. Everything else (`edition`, `rust-version`, `authors`, `license`, `repository`, `homepage`, `keywords`, `categories`) inherits from `[workspace.package]` in the root `Cargo.toml`. Don't hardcode these per-crate.

**Per-crate version is the one exception.** No stubs remain, so the 4-step ascend recipe is now historical — but two caveats still bite any PR that hand-bumps a version:

- **If a crate uses `paigasus-helikon-core` API added in the *same* PR, bump `core` too**, along with its `[workspace.dependencies]` pin and CHANGELOG. `cargo publish --verify` builds the tarball against the **registry** core, so otherwise the publish fails and release-plz deadlocks.
- **Any PR that hand-bumps a sibling must ALSO bump the facade** (`crates/paigasus-helikon/Cargo.toml` version + its self-pin + CHANGELOG). release-plz does not bump the facade for a sibling version that is already at target when the PR merges, so a manual bump silently leaves the facade advertising stale dep reqs. (`dependencies_update = true` only makes the release PR run `cargo update` on `Cargo.lock`; it does not cascade version bumps.)
- **A breaking bump of a crate needs a breaking bump of each crate that depends on it.** release-plz gives a dependent without its own commits only a patch bump (release-plz#1599), and users then get two copies of the crate. The `fmt` job runs `scripts/check-breaking-cascade.sh` to enforce this. See `docs/runbooks/release-ascend.md` → "A breaking change in a crate with dependents".
- Feature branches must match the `branch-names` ruleset (`feature/**` or `hotfix/**`); a `chore/**` branch is rejected at push with `GH013 … creations being restricted`.

Full lifecycle, the 4-step recipe, and the SMA-321/SMA-346 postmortems: `docs/runbooks/release-ascend.md`.

Third-party version pins live in `[workspace.dependencies]` (root). Members reference them via `dep.workspace = true`. Internal crate paths are also in `[workspace.dependencies]` so the facade can use `workspace = true` consistently.

## Non-obvious patterns to preserve

- **Feature naming**: kebab-case in `[features]` (`runtime-tokio`), snake-case in `pub use` aliases (`runtime_tokio`). They must stay paired across the facade's `Cargo.toml` and `src/lib.rs`.
- **`paigasus-helikon-cli` uses `autobins = false`** because the `paigasus-helikon` (hyphen) binary maps to `src/bin/paigasus_helikon.rs` (underscore — hyphens are illegal in Rust filenames). Removing `autobins = false` reintroduces a phantom `paigasus_helikon` binary that conflicts with the explicit `[[bin]]` entry.
- **`paigasus-helikon-macros` is a proc-macro crate from day one** (`[lib] proc-macro = true`). Don't convert it to a regular lib even though it currently has no macros.
- **The `paigasus-helikon` facade lib shares its name with the `paigasus-helikon` CLI binary by design** (Notion ref's "fully-qualified shim alias"). This produces a non-fatal `cargo doc` filename-collision warning. Don't "fix" it by renaming either — both names are user-facing API. The accepted future fix is `doc = false` on the CLI binary entry.
- **License is dual `Apache-2.0 OR MIT`** (decided 2026-05-20, reversing the 2026-05-16 MIT-only call). Both `LICENSE-APACHE` and `LICENSE-MIT` live at the repo root; the workspace metadata is `license = "Apache-2.0 OR MIT"`. Per Rust ecosystem convention — no Apache-only or MIT-only crates in the workspace. Contributions are accepted under the same dual license by default (the standard inbound-equals-outbound clause is restated in `README.md`).
- **MSRV is `1.95`** (workspace-package level). SMA-849 raised it from 1.94, because `parking_lot` 0.13 (through `tokio` 1.55) declares 1.95. The AWS SDK crates declare 1.94.1. If a dep raises MSRV, bump `rust-version` to what cargo demands rather than downgrading the dep.
- **Workspace-wide `missing_docs` enforcement** lives in root `Cargo.toml` (`[workspace.lints.rust] missing_docs = "warn"`). Each non-CLI crate opts in with `[lints] workspace = true`. The CLI overrides locally with `[lints.rust] missing_docs = "allow"` and does **not** include `workspace = true` — cargo treats `[lints] workspace = true` and an inline `[lints.<tool>]` table as mutually exclusive. When adding a new crate, copy the opt-in block. When adding a new `pub use` re-export to the facade, give it a `///` doc comment or `-D warnings` will fail the docs job.
- **`cargo msrv` has no `--workspace` flag of its own**, so the workspace check goes after `--`: `cargo msrv --path crates/paigasus-helikon-core verify -- cargo check --workspace --all-features --locked`. `--path` supplies the declared version. Don't check one crate only: the crates inherit one `rust-version`, but they have different dependencies.
- **Nightly is date-pinned** (`NIGHTLY_TOOLCHAIN: nightly-2026-05-01` at the workflow `env:` level in `ci.yml`, threaded into the doc-coverage script as `NIGHTLY_CHANNEL`). The rustdoc JSON coverage format is `-Z unstable-options` and can shift between nightlies; floating `nightly` would be a CI footgun. Bumping is a one-line follow-up chore, not an emergency.
- **Bootstrap commits on release infrastructure must use `chore(...)` or `docs(...)` types**, never `feat`/`fix`. release-plz parses every commit since the last per-crate tag — a `feat(workspace): ...` commit that touches every `Cargo.toml` would attribute a bump to every crate. The SMA-307 bootstrap PR followed this rule; the same rule applies to any future `release-plz.toml` or `release-plz.yml` edits.

## Model routing

The general tiering rules are in the global `~/.claude/CLAUDE.md`. Only the repo-specific rules are here.

- **Use Opus for release work.** This covers release-plz, the stub-ascend recipe, a hand-bumped crate version, and any red required gate. A wrong answer breaks a publish; see `docs/runbooks/release-ascend.md`.
- **Haiku can read CI output.** Change to Opus when the question becomes *why* a required gate is red.

## Workflow conventions

- Branch per Linear issue: `feature/<sma-####>-<kebab-title>`. The branch name is pre-computed in each Linear ticket's `gitBranchName` field.
- Design artifacts per ticket (`docs/superpowers/specs/YYYY-MM-DD-<topic>-design.md`, `docs/superpowers/plans/YYYY-MM-DD-<topic>.md`) land on the feature branch alongside the implementation — not pre-merged to `main`.
- **Keep the public mdBook (`docs/book/`) current — update it in the same PR as any user-facing change.** Before opening a PR, check whether the work changes public API, the quickstart/example flow, the crate roster (incl. a stub crate ascending to published), or a documented concept; if so, bring the affected `docs/book/src/*.md` page(s) into line on the same branch. The book is published from `main` and drifts silently otherwise — it sat as the untouched SMA-311 scaffold (13/17 pages still `> **Stub.**`) through all of Stage 1 before anyone noticed; SMA-423 is the one-time catch-up, and this rule keeps the backlog from rebuilding. A pure-internal change (refactor, CI, deps, release plumbing) needs no book edit — but make that a conscious call, not a silent skip. `mdbook build docs/book` must stay clean (`[output.linkcheck] warning-policy = "error"`). The `fmt` job runs `scripts/check-book-sync.sh`. It fails on a Helikon version pin, a missing feature or crate row, or a count of crates, adapters, providers, backends, runtimes or members in prose. The check does not find every drift. For example, it misses a count written as "both" and lists outside the guarded set. The known gaps are in `docs/runbooks/ci-architecture.md` → "mdBook sync check (SMA-545)". Review those cases by hand.
- **Keep crate `README.md` files current — update the affected crate's README in the same PR as any change to its public surface.** The `README.md` of each published crate is its crates.io (and docs.rs landing-sidebar) page — no crate sets an explicit `readme`, so Cargo uses the default `README.md`. Before opening a PR, for every crate the work touches check whether the change affects that crate's public API / usage example, its install or feature story, or its published status (a stub ascending to published, a renamed/added feature flag); if so, bring its `crates/<crate>/README.md` into line on the same branch — and also the facade `crates/paigasus-helikon/README.md` and the root `README.md` whenever the crate roster or the feature → module map changes. README install snippets deliberately use drift-free `cargo add` (no hardcoded versions), so a routine version bump alone needs no README edit. Like the mdBook, the READMEs drift silently otherwise — they sat as untouched 3-line SMA-304 stubs (`Stub — see SMA-304`) through all of Stage 1 while ten crates shipped real implementations; SMA-424 is the one-time catch-up, and this rule keeps the backlog from rebuilding. A pure-internal change (refactor, CI, deps, release plumbing) needs no README edit — but make that a conscious call, not a silent skip.
- Commit prefix: `<type>(<scope>): SMA-### <message>` (e.g. `feat(facade): SMA-304 ...`).
- **PR titles must satisfy two independent rules from `pr-title.yml`** (`amannn/action-semantic-pull-request`):
  1. **Full Conventional Commits format.** The action enforces a valid `type(scope):` prefix from the action's configured `types` list — independent of the subject regex. `SMA-317 add anthropic provider` (no prefix) fails; `feat(providers-anthropic): SMA-317 add anthropic provider` passes.
  2. **Subject must start lowercase after the `SMA-###` prefix.** The `subjectPattern: ^([A-Z]{2,4}-\d+ )?[^A-Z].+$` rejects `feat(core): SMA-314 LlmAgent + ...` because `L` is uppercase; lead the subject with a lowercase verb (`add`, `wire`, `pin`, `promote`, `implement`, `fix`).
  Per-commit Conventional Commit titles on the feature branch don't trip either rule — only the PR title (which becomes the squashed `main` commit) is gated.
- Linear auto-closes the linked SMA-* issue when its PR merges; no manual status move needed.
- **Always implement GitHub Actions against the latest stable major**, pinned to a commit SHA (never a moving `@vN` tag), keeping the human-readable version as a trailing `# vX.Y.Z` comment **on the `uses:` line**, so the SHA is auditable. The comment must end with the version: Dependabot updates only a same-line comment that ends with the old version, so a version on its own line above the step goes stale on every bump (SMA-744). This rule applies only to pins of a tagged release. `dtolnay/rust-toolchain` is pinned to an untagged `master` commit, so it has no version comment. Do not add one, because no tag gives a correct version. The `gh-actions` Dependabot group sets no `update-types`, so its configuration permits major bumps in the same grouped PR. Do not depend on that: `actions/checkout` still sat on v6.0.2 until SMA-486 bumped it by hand, so **check for a new major by hand**. `dtolnay/rust-toolchain` is a special case: it ships rolling branches and a periodically re-pointed `v1` tag, so confirm the direction (`ahead_by > 0, behind_by == 0`) before accepting any bump — the naive "bump to latest release" recipe once would have proposed an ~11-month downgrade. Independently and permanently: every site pinning it **must** pair the SHA with an explicit `with: toolchain: …`, because a SHA ref carries no toolchain selector. Recipes and history: `docs/runbooks/github-actions-pinning.md`.
- **After a PR merges to `main`, release-plz opens/updates a `chore: release` PR** (authored by the paigasusbot App) carrying the version bumps + CHANGELOG; in the normal flow **merging that PR is what publishes to crates.io** (the merged feature PR left versions matching the registry, so its own `main` push publishes nothing). The exception is a PR that bumps its own version — the stub-ascend ritual — which publishes on its own merge with no separate release PR. Check the release PR after every merge and watch its CI — its release-PR `cargo update` can pull a fresh advisory that reddens `audit`/`deny` on the bot PR **only** (independent of `main`); fix with a `chore(deps)` pin and release-plz regenerates the PR clean.

## CI

`.github/workflows/ci.yml` runs nine jobs on every PR (`commits` is PR-only; the other eight also run on push to `main`): `fmt`, `clippy`, `test` (matrix `{ubuntu, macos, windows} × {stable, 1.95}`, `fail-fast: false`), `build-no-default-features`, `docs` (`RUSTDOCFLAGS=-D warnings`), `doc-coverage` (gated at `DOC_COVERAGE_THRESHOLD`, default 80%), `commits` (`convco check`), `sessions-it` (Postgres/Redis, path-filtered), and `markdown-lint`. The `paigasus-helikon-cli` crate is excluded from both the `missing_docs` lint and the coverage aggregator until its public API stabilizes.

`.github/workflows/integration.yml` runs `temporal-it`, `litellm-it`, `agentcore-image` and `os-sandbox-arm` as **signal-only** jobs, deliberately outside `ci.yml` so an expected flake cannot make "ci is red on `main`" meaningless. **Signal-only means *not listed as required*, never `continue-on-error`.**

`.github/workflows/msrv.yml` checks the full workspace on exactly the declared MSRV. Its job `verify` is a required check.

Supply-chain workflows (`audit.yml`, `deny.yml`, `sbom.yml`) are separate from `ci.yml` because they have independent triggers and failure semantics. `audit.yml` and `deny.yml` both run on push to `main`, PRs, a daily cron, and `workflow_dispatch`, so `main` is re-evaluated daily at exactly PR severity.

**To read an audit verdict, use the Checks API, not the legacy commit-status API** — the latter returns only `CodeRabbit` on this repo, rendering a confident `state: success` that contains no audit verdict whatsoever:

```bash
gh api repos/SMK1085/paigasus-helikon/commits/main/check-runs \
  --jq '.check_runs[] | select(.name=="audit" or .name=="deny") | {name, status, conclusion}'
```

Note also that the `scheduled-audit` job's green status means nothing at any severity — read the *run* conclusion, never that job's status.

The required-status-check contexts gated on `main` are (bare job names, as posted by the GitHub Actions app): `fmt`, `clippy`, `test (ubuntu-latest, stable)`, `test (macos-latest, stable)`, `test (windows-latest, stable)`, `docs`, `doc-coverage`, `book-build`, `commits`, `pr-title`, `audit`, `deny`, `sessions-it`, `build-no-default-features`, `markdown-lint`, `verify`. The macOS job is required because it is the only gate that compiles and runs the Seatbelt backend; the Windows job because it is the only gate that exercises the Windows timeout path in `paigasus-helikon-tools` — `cmd /C` process spawning and a `TerminateProcess`-based kill, which unlike the unix path has no process-group semantics and assigns a real exit code (SMA-569); `sessions-it` because it is the only gate that runs the live Postgres/Redis session backends; `build-no-default-features` because it is the only gate that compiles `runtime-axum` and `runtime-actix` with default features off. `verify` is required because it is the only gate that checks each workspace member on exactly the declared MSRV. A release PR once made that value false (SMA-849). The canonical declaration is `.github/rulesets/main-protection-checks.json` (see CONTRIBUTING.md → "Repo configuration"). Other matrix variants (the `1.95` legs) run as signals only.

These pins are hand-bumped with nothing tracking them: `TEMPORAL_CLI_VERSION`/`TEMPORAL_CLI_SHA256` in `integration.yml`, `LITELLM_IMAGE` in `integration.yml`, `NIGHTLY_TOOLCHAIN` in `ci.yml`, `convco@…` in `ci.yml`'s `commits` job, `cargo-msrv@…` in `msrv.yml`, `MDBOOK_VERSION`/`MDBOOK_LINKCHECK_VERSION` in `docs.yml`, and `markdownlint-cli2` via `package-lock.json`. **A checksum mismatch is never a signal to update the digest** — the causes are, in order, a truncated download, an upstream re-tag, and tampering; verify upstream independently first.

**The workspace needs no system `protoc`** (SMA-623): `temporalio-client`'s `vendored-protox` feature compiles the Temporal protos with `protox`. `ci.yml` sets `PROTOC` to a path that does not exist, and `build-no-default-features` asserts that the feature is active. If a build fails with "Could not find `protoc`", do not add a `protoc` install — find which build script calls it. Rationale and recovery: `docs/runbooks/ci-architecture.md` → "protoc and protox".

Job-by-job rationale, the audit/deny signal semantics, and the incident history behind all of the above: `docs/runbooks/ci-architecture.md`.

**GitHub's 10 GB Actions cache limit is a standing constraint, not a one-time cleanup** (SMA-618): it is GitHub's **default**, not a hard ceiling — a repo admin, org owner or enterprise owner can raise it (user-owned repos up to 10 TB) at additional storage cost, and SMA-618 deliberately chose to fit inside it rather than pay. Enforced at 10 **GiB** (10,737,418,240 bytes) despite the "10 GB" wording. Going over fails nothing — it just triggers silent LRU eviction that makes CI legs run cold at random. `cache-budget.yml` monitors it daily and warns (never fails) above 8.5 GiB. Caches are saved **only** from `main` (each `Swatinem/rust-cache` site has `save-if: ${{ github.ref == 'refs/heads/main' }}` or a literal `false`) so a PR job can still restore an entry `main` wrote but never writes a competing `refs/pull/N/merge` entry that evicts it. The `CARGO_*`/`RUST*`-prefixed workflow env that `rust-cache` hashes into its key must stay byte-identical across every cache-bearing workflow, enforced by `scripts/check-cargo-profile-env-sync.sh` running as a step in `fmt`. `audit` and `deny` deliberately cache no `target/` directory — neither compiles the workspace, so it was pure waste against the fixed budget.  CI also sets **`CARGO_PROFILE_DEV_DEBUG: line-tables-only`** (SMA-618 PR 2), which measured a **16.5% cut in total cache bytes** — 14-29% on the `test` legs and exactly 0% on `clippy`/`docs`/`doc-coverage`, which are metadata-mode builds with no debug info to remove. (A local sample of the largest `.rlib` files suggested 79%; do not extrapolate an aggregate from its densest component.) Keeping line tables preserves file:line in panic backtraces. Like `CARGO_TERM_COLOR`, it is **inside** rust-cache's key, so it must be byte-identical in every cache-bearing workflow — adding it to one and not the rest silently splits the cache rather than failing. `prefix-key: v2` marks the SMA-1027 generation, so any surviving `v0-` or `v1-` entry is stale and safe to purge — note it **replaces** the default `v0-rust` entirely, so keys read `v2-<job>-...`, not `v2-rust-<job>-...`. The keys of `test` also have the toolchain (`v2-stable-test-...`), and the shared entry is `v2-metadata-...`. `clippy` and `docs` share one entry via `shared-key: metadata`, with `clippy` the sole writer and `docs` carrying a literal `save-if: false`; exactly one site may save a shared key, and the guard enforces it. Each site that saves `target` has a clean-build step after its cache step, which deletes `target` when `main` has no exact cache match (SMA-1027). `scripts/check-cargo-profile-env-sync.sh` also checks that step, each `save-if` value and that all sites have the same `prefix-key`. `cache-prune.yml` deletes replaced `main` entries after each `ci` run of a `push` on `main`. Full rationale: `docs/runbooks/ci-architecture.md` → "Actions cache budget".

The **`microvm`/forkd live-KVM path is not validated locally or in GitHub CI** — the dev host is arm64 macOS (no `/dev/kvm`) and GitHub runners have none. Validate it on a **GCP nested-virtualization VM** (Ubuntu 24.04 — the forkd binaries need glibc ≥ 2.38; Intel `n2`) per `docs/runbooks/forkd-live-validation.md`. The `tests/forkd_live.rs` tests are env-gated (`FORKD_URL` / `FORKD_TOKEN` / `FORKD_SNAPSHOT`) and loud-skip when no controller is configured, so `cargo test` stays green without one.

## Local hooks

Hooks are managed via `cargo-husky` (user-hooks mode) and live in `.cargo-husky/hooks/`. They install into `.git/hooks/` on the next dev-dep realization of `paigasus-helikon`. To force a re-install after editing one: `rm -rf target/debug/build/cargo-husky-* && cargo test -p paigasus-helikon --no-run`.

- **`commit-msg`** — runs `convco check --from-stdin` (enforces the `.versionrc` allowlist).
- **`pre-commit`** — intentional no-op (`exit 0`). The file exists to claim the slot so future cargo-husky upgrades don't fill it in with surprise behavior.
- **`pre-push`** — runs `cargo fmt --all -- --check`, `cargo clippy --workspace --all-features --all-targets -- -D warnings`, and `convco check <merge-base>..HEAD`. Catches the three fastest CI gates pre-push; deliberately omits `cargo test` and `cargo doc` (too slow for every push). Bypass for WIP branches: `git push --no-verify`.

Three rules here are easy to get wrong, and each has already cost a debugging session:

- **The re-install silently does nothing inside a git worktree** — cargo-husky searches for a `.git` *directory* and a worktree's is a file, so it installs nothing and the old hook keeps running. Run the re-install from the **main checkout**, and verify with `grep` against the installed copy rather than assuming.
- **Never hand-copy a hook onto `.git/hooks/<name>`** — on this machine the Entire CLI owns `pre-push` and chains to `.git/hooks/pre-push.pre-entire`. The cargo-husky hook is at the end of that chain. Follow the chain to its end first and install into that slot. A push without clippy output means that the chain is broken; the runbook has a test command.
- **The convco baseline must be a merge-base, not a branch tip** — `convco check A..B` silently falls back to walking the entire history when `A` is not an ancestor of `B`, rejecting correct branches with failures the author did not write.

Mechanics and the SMA-547 postmortem: `docs/runbooks/local-hooks.md`.

## Fixture line endings

`.gitattributes` pins `crates/paigasus-helikon-providers-anthropic/tests/fixtures/*.txt` to `text eol=lf`. The streaming tests `include_str!` the SSE fixtures and split them on literal `\n` delimiters; without this, Windows checkouts produce CRLF bytes and the literal-string splits return one part instead of two. When adding wire-format fixtures elsewhere that the test code parses byte-level, extend the rule.

Provenance headers for wire-format fixtures follow `CONTRIBUTING.md` → "Wire-format fixtures".

## Cargo.lock

Committed (workspace contains a binary).

<!-- entire-agent:begin -->
Read .entire/agent-guide.md for this repository's workflow, source inspection, and verification guidance.
@.entire/agent-guide.md
<!-- entire-agent:end -->
<!-- The Entire CLI owns the block below and writes it again on each update. Its
     placeholder in angle brackets is not HTML, so MD033 is off around it. -->
<!-- markdownlint-disable MD033 -->
<!-- entire-brain-remember:begin -->
When you verify a new decision, failure cause, or constraint, check the earlier Brain results.
Save each new lesson and its reason after the final commit and before you push.
If you do not commit, save new lessons before your final answer.
Skip known facts, routine checks, temporary failures, and inconclusive measurements.
Use entire brain remember "<lesson and reason>" --path project.development.lesson --json
Choose a specific three-part path when possible, for example constraints.testing.fixtures.
<!-- entire-brain-remember:end -->
<!-- markdownlint-enable MD033 -->
