# Contributing to Paigasus Helikon

This file documents the policies CI enforces. Reviewers will not relitigate what the gates have already checked — failing CI blocks merge.

## Code of Conduct

This project follows the [Contributor Covenant 2.1](./CODE_OF_CONDUCT.md). By participating, you agree to its terms. Report unacceptable behavior to `dev@paigasus.com`.

## Branch naming

All non-bot branches must follow this convention:

```text
^(feature|hotfix)\/[a-z0-9._-]+$
```

The `branch-names` repository ruleset (`.github/rulesets/branch-names.json`) enforces the **prefix** — any branch that is not `main`, not under `refs/heads/feature/**`, and not under `refs/heads/hotfix/**` is rejected on creation, update, or deletion. Two tool namespaces are also excluded, and contributors must not use them for their own work: `refs/heads/release-plz-**` (release-plz release branches) and `refs/heads/entire/checkpoints/**/*` (Entire session checkpoints). The deletion rule is in a second ruleset, `branch-names-deletion` (`.github/rulesets/branch-names-deletion.json`). It has the same exclusions and also excludes `refs/heads/dependabot/**/*`, so a merged Dependabot branch can be deleted (SMA-1154). The character-set portion (`[a-z0-9._-]+`) is a social convention rather than a hard gate, because GitHub's `branch_name_pattern` rule (which would have enforced the full regex) is not available on user-owned repository rulesets. Linear's "Copy git branch name" produces compliant names (e.g. `feature/sma-305-ci-build-test-clippy-fmt-matrix`), so following Linear avoids the character-set ambiguity in practice.

`release-plz[bot]` and `dependabot[bot]` are allow-listed bypass actors for their own automation branches.

## Conventional Commits

Every commit message **and** every PR title must conform to
[Conventional Commits 1.0](https://www.conventionalcommits.org/en/v1.0.0/),
with the type and scope constrained as below. Three layers enforce
this:

| Layer | Fires when | Bypass |
| --- | --- | --- |
| Local `commit-msg` hook | `git commit` | `git commit --no-verify` |
| `ci / commits` job | PR open + sync | none — fix the message |
| `pr-title / pr-title` job | PR open/edit/sync | none — fix the title |

### Allowed types and semver effect

This project is currently pre-1.0 (`0.x.y` across every crate);
release-plz applies its own pre-1.0 bump rules — consult the
[release-plz docs](https://release-plz.dev/docs) for the exact
mapping in effect today. The table below shows the **post-1.0**
mapping that becomes operative after the first `1.0.0` release:

| Type | Semver effect (post-1.0) | Use for |
| --- | --- | --- |
| `feat` | minor | New user-visible capability |
| `fix` | patch | Bug fix |
| `feat!` or any type with `BREAKING CHANGE:` footer | major | API break |
| `chore`, `docs`, `refactor`, `test`, `perf`, `style`, `build`, `ci`, `revert` | none | Everything else |

### Scope allowlist

Scope is optional. If present, must match one of:

- **Crate scopes** (one per workspace member, facade collapsed to `facade`):
  `core`, `cli`, `facade`, `macros`, `mcp`, `tools`, `evals`,
  `providers`, `providers-openai`, `providers-anthropic`,
  `runtime`, `runtime-tokio`, `runtime-axum`, `runtime-temporal`, `runtime-agentcore`,
  `runtime-actix`
- **Cross-cutting scopes:** `workspace`, `workflows`, `ci`, `deps`,
  `release`, `repo`, `docs`, `contributing`, `readme`, `claude`,
  `spec`, `specs`, `plan`, `lints`

Canonical source is [`.versionrc`](./.versionrc). The
`pr-title.yml` workflow mirrors the same list — they must change
together.

### Examples

Valid:

```text
feat(core): SMA-304 add Model trait
fix(providers-openai): SMA-312 handle 429 retry-after header
chore(deps): bump tokio from 1.40 to 1.41
docs(contributing): SMA-310 document supply-chain section
ci(workflows): SMA-306 add cargo-audit workflow
feat(facade)!: SMA-400 reshape feature flag names
```

Invalid:

```text
wip                                  # no type
fix typo                             # no type/scope structure
Update README                        # wrong format; PR title would also fail subjectPattern
feat(unknown-scope): SMA-### foo     # scope not in allowlist
feat(core): Add Model trait          # PR title would fail subjectPattern (uppercase start)
```

### Optional Linear ticket prefix

Include `SMA-###` in the subject when the change is tied to a Linear
ticket. This is recommended for traceability but **not** CI-enforced
— bot commits (Dependabot, release-plz) don't carry an SMA-### and
are exempt. The PR-title check accepts both `feat(core): add foo`
and `feat(core): SMA-304 add foo`.

The PR-title regex tolerates any 2–4 letter Linear-style project
prefix followed by a hyphen and digits (`[A-Z]{2,4}-\d+`), not only
`SMA-`. If a second Linear project ever lands in this repo, that
project's prefix passes the same gate without a config change.

### Local commit-msg hook

The hook is a POSIX `sh` script and works on Unix, macOS, and
Windows via Git Bash or WSL (plain PowerShell will not invoke it).
Installation is driven by `cargo-husky`'s build script, which fires
when the facade's dev-deps are realized. After cloning, run once:

```bash
cargo test -p paigasus-helikon --no-run
```

This compiles cargo-husky's build script, which copies
`.cargo-husky/hooks/commit-msg` (at the workspace root) into
`.git/hooks/`. Verify with `ls .git/hooks/commit-msg`.

The hook execs `convco check`. If `convco` is not on `$PATH`, the
hook prints an install hint and exits non-zero:

```bash
cargo install convco --locked
# or, faster (prebuilt binary):
cargo binstall convco
# or, macOS:
brew install convco
```

(`cargo install convco --locked` builds from source and requires `cmake`; on machines without `cmake`, prefer `cargo binstall` or `brew install`.)

Emergency bypass (use sparingly):

```bash
git commit --no-verify -m "..."
```

CI re-runs the same checks regardless of `--no-verify`, so anything
the bypass lets through still has to be fixed before merge.

### Bot exceptions

- `dependabot[bot]` commits use `chore(deps): …` — valid under the allowlist.
- `release-plz[bot]` commits use `chore: release v…` — valid (scope optional).

No bot bypass is configured. If a future bot's output violates the
allowlist, amend the spec and the allowlist *before* enabling the
bot — not after.

## Build prerequisites

To build the workspace, you need only the Rust toolchain (rustup; see [MSRV](#msrv) below). You do not need a system `protoc` (Protocol Buffers compiler).

`paigasus-helikon-runtime-temporal` depends on `temporalio-protos`, which compiles `.proto` files at build time. The root `Cargo.toml` enables the `vendored-protox` feature on `temporalio-client`. With this feature, `temporalio-protos` and `prost-wkt-types` (the only two crates in the graph that compile `.proto` files) use `protox`, a protobuf compiler in pure Rust, instead of a system `protoc` (SMA-623).

CI sets `PROTOC` to a path that does not exist, so a build script that calls `protoc` fails the required gates. If a local build fails with "Could not find `protoc`", a dependency has started to call `protoc`. Do not install `protoc` to make the error go away. Read the "protoc and protox" section of `docs/runbooks/ci-architecture.md` first.

## MSRV

The workspace MSRV is **1.95** (declared in `[workspace.package].rust-version`). If a dependency raises the floor, bump `rust-version` to the version cargo demands — do **not** downgrade the dependency.

CI verifies MSRV two ways:

1. The `ci / test (… , 1.95)` matrix rows compile and test the workspace on the newest 1.95 patch release. The `fmt` job fails if the matrix value and `rust-version` differ.
2. `msrv / verify` is a required check. It checks each workspace member with all features on exactly the declared version:

   ```bash
   cargo msrv --path crates/paigasus-helikon-core verify -- \
     cargo check --workspace --all-features --locked
   ```

`cargo msrv` has no `--workspace` flag of its own, so the workspace check goes after `--`. `--path` supplies the declared version. The crates inherit one `rust-version`, but they have different dependencies. Thus a check of one crate does not prove the others.

## Docstring coverage

Every `pub` item in non-CLI crates must have a doc comment. The CI gate is workspace-wide ≥ **80%**, configurable via `DOC_COVERAGE_THRESHOLD`. The CLI crate (`paigasus-helikon-cli`) is exempt until its public surface stabilizes (see the SMA-305 design spec §7).

The policy lives in `Cargo.toml`:

```toml
[workspace.lints.rust]
missing_docs = "warn"
```

Each non-CLI crate opts in with:

```toml
[lints]
workspace = true
```

The CLI opts out with:

```toml
[lints.rust]
missing_docs = "allow"
```

To check coverage locally:

```bash
rustup toolchain install nightly-2026-05-01     # one-time
DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 \
  bash scripts/check-doc-coverage.sh
```

The CI job posts a per-crate breakdown to the PR's Checks tab via `$GITHUB_STEP_SUMMARY`.

## Wire-format fixtures

A wire-format fixture is a file or test script that stands in for the bytes a provider sends. A reader must know which bytes are real and which bytes are not. Five rules apply.

SMA-585 shows the risk. `responses_tool_call.txt` is a CAPTURED fixture, but the file ended with a `[DONE]` line that the Responses endpoint does not send. The header did not record the line.

1. **Label.** Each fixture states its provenance. Use one of three labels: CAPTURED (name the endpoint, the model and the date), HAND-AUTHORED, or CAPTURED with named reconstructed parts.
2. **Edits.** A CAPTURED fixture lists every edit from the raw capture in three parts: Removed, Added and Changed. Changed covers reorders, reformats and value edits. Write "nothing" only when the record shows that a part is empty. If the raw capture is not available, write "not recorded" for a part that you cannot check, and say what evidence exists. The header of `crates/paigasus-helikon-providers-openai/tests/fixtures/responses_tool_call.txt` is the worked example.
3. **Hand-authored shapes.** A HAND-AUTHORED fixture names the source of each shape. The source is a capture or a vendored type. Do not copy framing from a different endpoint or API.
4. **No conformity edits.** Do not add, remove or reorder a line to make a fixture match a sibling fixture. If you must, record the edit under Changed.
5. **Where the header goes.** An SSE fixture or other text fixture carries a `:` comment header. The header ends at the first `event:` or `data:` line, or at the first line that starts with `{` in a fixture with a JSON body. A format with no comment syntax records its provenance in the doc comment of the test that loads it. An inline wire helper in test code cites its source in the same way. A synthetic addition in a test script is allowed if its doc comment says that it is not captured, as the Gemini `done()` in `tests/provider-stream-conformance/tests/conformance.rs` does.

Bedrock live captures, and the steps to remove account data before you commit a capture, are in `docs/runbooks/bedrock-live-capture.md`.

## Documentation site

The public docs site is built from `docs/book/`.

```bash
cargo install mdbook --version 0.4.43 --locked
cargo install mdbook-linkcheck --version 0.7.7 --locked
cd docs/book && mdbook serve
```

`mdbook serve` opens `http://localhost:3000` with live-reload. The CI `book-build` job runs `mdbook build`, which includes linkcheck because the `[output.linkcheck]` backend is declared in `book.toml`; broken internal links fail the build.

Deployment to GitHub Pages happens automatically on push to `main` via `.github/workflows/docs.yml`. The repo's Pages source is configured as **GitHub Actions** (Settings → Pages); future contributors do not need to touch this setting unless the workflow's deploy strategy changes.

The `mdbook build` output lands under `docs/book/book/html/` (because the `[output.linkcheck]` backend reorganizes the output tree). This path is only relevant for CI artifact uploads — `mdbook serve` reads from its own in-memory tree.

In `crates/paigasus-helikon/README.md` specifically, tag prose snippets ` ```text `
or ` ```ignore ` — never a bare ` ```rust `. That file is `include_str!`'d into the
facade's rustdoc, so a `rust` fence becomes a doctest that CI's test gate will run.

## Local pre-PR checklist

Run these before pushing — they are the same gates CI runs:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
DOC_COVERAGE_THRESHOLD=80 NIGHTLY_CHANNEL=nightly-2026-05-01 \
  bash scripts/check-doc-coverage.sh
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

The Markdown gate needs Node (>= 22). `check-doc-coverage.sh`,
`check-breaking-cascade.sh`, `check-breaking-cascade-selftest.sh`,
`check-release-gaps-selftest.sh`, `prune-actions-cache-selftest.sh` and
`apply-repo-config-selftest.sh` need `jq`.
`check-doc-coverage.sh`, `check-cargo-profile-env-sync.sh` and its self-test use
`mapfile`, so they need bash >= 4.0. macOS ships bash 3.2, on which they fail with
`mapfile: command not found`. Use `brew install bash` to correct this. All other
items in that list need only the Rust toolchain.
`markdownlint-cli2` is pinned exactly in `package-lock.json` and is
**not** tracked by Dependabot — bumping it is a deliberate act, like
`NIGHTLY_TOOLCHAIN`. `npx markdownlint-cli2 --fix` resolves most findings
mechanically; review the diff before committing, since a few fixes edit content
rather than whitespace.

Optionally (CI also runs this):

```bash
cargo install cargo-msrv@0.19.6 --locked
cargo msrv --path crates/paigasus-helikon-core verify -- \
  cargo check --workspace --all-features --locked
```

The [MSRV](#msrv) section explains this command.

To exercise the OpenAI provider against the real API, set `OPENAI_API_KEY` and run `cargo test -p paigasus-helikon-providers-openai -- --ignored`. Those `--ignored` provider tests are not part of CI. The other env-gated live suites are: `.github/workflows/integration.yml` runs the Temporal integration suite (`temporal-it`, with `HELIKON_REQUIRE_TEMPORAL=1` so a missing server fails the job instead of skipping silently), the LiteLLM provider's live suite (`litellm-it`, with `HELIKON_REQUIRE_LITELLM=1`; it needs no API key, because the job starts a local LiteLLM proxy that has only `mock_response` deployments) and the AgentCore image size/cold-start gates (`agentcore-image`, on an arm64 runner) as signal-only, non-required jobs. To run the LiteLLM suite locally, see "Live suite" in the [crate README](crates/paigasus-helikon-providers-litellm/README.md#live-suite). For the promotion bar, see [`docs/runbooks/ci-architecture.md`](docs/runbooks/ci-architecture.md) → "integration.yml — the signal-only tier".

## Supply-chain security

Three workflows complement CI and gate PRs alongside the build matrix:

- `audit` — `cargo audit --deny warnings` against the [RustSec Advisory DB](https://rustsec.org/).
  Runs on every PR, every push to `main`, a daily cron at 06:00 UTC, and on
  demand via `workflow_dispatch`. The daily run uses the same job and the same
  command as the PR gate, so `main` cannot report green on an advisory that
  would redden a PR (SMA-479). A second job, `scheduled-audit`, runs
  `rustsec/audit-check` on the cron purely to auto-file a GitHub issue — it
  never fails, at any severity, so read the run's conclusion rather than that
  job's status.
- `deny` — `cargo deny --all-features check` enforces the license allowlist,
  ban list, source registry restrictions, and a second advisory pass. Policy
  lives in `deny.toml` at the workspace root. Same trigger set as `audit`, with
  the cron offset to 06:17 UTC. The job first runs
  `scripts/check-advisory-ignore-sync.sh`, which fails if the
  `[advisories].ignore` lists in `deny.toml` and `.cargo/audit.toml` have
  diverged — keep the two in sync, as the note below requires.
- `sbom` — on every `paigasus-helikon-v*` tag push, generates a CycloneDX SBOM via
  `cargo-cyclonedx` and uploads it as a release asset.

Local repro:

```bash
cargo install cargo-audit cargo-deny cargo-cyclonedx   # one-time
cargo audit --deny warnings
cargo deny --all-features check
cargo cyclonedx --manifest-path crates/paigasus-helikon/Cargo.toml \
  --format json --spec-version 1.5 --all-features
```

Adding a new dependency that pulls a license outside the allowlist will fail
`deny`. Either add the license to `deny.toml`'s `[licenses].allow` list (if
permissively compatible) or carve a per-crate exception under
`[licenses].exceptions`. Do **not** lower `confidence-threshold` or add to
`[advisories].ignore` without recording a rationale in the same commit.

Dependabot watches `cargo` and `github-actions` weekly (Monday 06:00 UTC),
and groups the updates. For `cargo`, some dependency families (for example
`temporalio*` and `tokio*`) have their own group, which takes every update
type. For all other crates, major bumps go into the `rust-major` group, so
breaking changes are reviewed apart from patch and minor bumps
(`rust-minor-patch`). For `github-actions`, the `gh-actions`
group takes every update type, so a major action bump arrives in the same PR
as the patch and minor bumps.

## Reporting security issues

Please do not file public issues for vulnerabilities. See [SECURITY.md](./SECURITY.md) for the private reporting channel.

## Repo configuration

Branch protection, branch-name enforcement, CODEOWNERS, and merge-method
settings are checked in as JSON + a POSIX `sh` apply script. The script uses a
`jq` program to compare the rulesets:

| File | Purpose |
| --- | --- |
| `.github/CODEOWNERS` | Review routing — currently `* @SMK1085`. |
| `.github/rulesets/main-protection-checks.json` | Required status checks, linear history, no force-push, no deletion. Enforced on admins (no bypass). Required contexts: `fmt`, `clippy`, `test (ubuntu-latest, stable)`, `test (macos-latest, stable)` (required because it is the only gate that compiles and runs the Seatbelt backend), `test (windows-latest, stable)` (required because it is the only gate that exercises the Windows timeout path in `paigasus-helikon-tools` — `cmd /C` process spawning and a `TerminateProcess`-based kill, which unlike the unix path has no process-group semantics and assigns a real exit code; SMA-569), `docs`, `doc-coverage`, `book-build`, `commits`, `pr-title`, `audit`, `deny`, `sessions-it` (required because it is the only gate that runs the Postgres/Redis session backends against live servers), `build-no-default-features` (required because it is the only gate that compiles both `runtime-axum` and `runtime-actix` with `--no-default-features`, catching `openapi`-feature-gating regressions, plus a `cargo tree` assertion that axum does not leak into the `runtime-actix` feature graph), `markdown-lint` (required because it is the only gate that lints the published Markdown surfaces — the mdBook, every crate README, the repo-root docs, and the runbooks — against `.markdownlint-cli2.jsonc`), `verify` (the `msrv` workflow; required because it is the only gate that checks each workspace member on exactly the declared MSRV. A release PR once made that value false; SMA-849). |
| `.github/rulesets/main-protection-reviews.json` | 1 approval, dismiss stale, CODEOWNERS review, thread resolution. It also requires one more approval for a Copilot pull request without a human collaborator (`require_extra_approval_for_unattributed_changes`). `required_reviewers` is empty. Admin role bypass — solo-maintainer self-merge is intentional and will auto-engage for non-admins once a second human joins. |
| `.github/rulesets/branch-names.json` | `creation` / `update` blocked on branches not under `refs/heads/feature/**`, `refs/heads/hotfix/**`, `refs/heads/release-plz-**`, `refs/heads/entire/checkpoints/**/*`, or `refs/heads/main`. `release-plz-**` lets release-plz make and update its release branches; `entire/checkpoints/**/*` lets the Entire pre-push hook sync session checkpoints to `entire/checkpoints/v1` (SMA-780). Other `entire/` branches stay blocked. Use `**/*`, not a trailing `**`, for a branch name with more than one `/` level: GitHub matches with `fnmatch` path rules, and `refs/heads/entire/**` does not match `entire/checkpoints/v1`. Enforces the *prefix* portion of the documented branch-naming convention (full regex isn't enforceable on user-owned repository rulesets — `branch_name_pattern` is org-only). Bypass: dependabot (resolved at apply time) + the maintainer's private release-plz App `paigasusbot` (hardcoded ID — private Apps can't be looked up via the public `/apps/{slug}` endpoint). |
| `.github/rulesets/branch-names-deletion.json` | `deletion` blocked on the same branches as `branch-names.json`, except `refs/heads/dependabot/**/*` (SMA-1154). One ruleset has one set of conditions for all its rules, so the `deletion` rule has its own file. The exception lets GitHub or a maintainer delete a Dependabot branch after its PR merges. `creation` and `update` stay blocked there for each actor that is not a bypass actor, so a maintainer still cannot push to these branches. The pattern is `**/*` because each Dependabot branch name has more than one `/` level. Keep the first five exclusions and the bypass actors the same as in `branch-names.json`. |
| `scripts/apply-repo-config.sh` | Idempotent applier. Before the first write, it compares each ruleset file with the live ruleset (`scripts/ruleset-drift.jq`). Without `--allow-removals`, it stops if a live ruleset has a field, parameter or rule that its file does not declare (array entries are an exception, see below). Resolves bot App IDs at apply time and POST/PUTs each ruleset; sets merge methods + squash-commit format via a direct `gh api -X PATCH` call (not `gh repo edit` — its boolean toggles silently drop `=false` and it doesn't expose `--squash-merge-commit-title`). |

To re-apply after `gh auth login`, first compare without a write. Then apply:

```bash
sh scripts/apply-repo-config.sh --check   # compare only, no write
sh scripts/apply-repo-config.sh           # compare, then write
```

The script stops before its first write if a live ruleset has a field,
parameter or rule that its file does not declare. To keep the item, declare it
in the file. To remove it, run the script with `--allow-removals`.

An array entry that is only live, such as a required check or a bypass actor,
does not stop the script. The script prints it as `CHANGED`, and the write
removes it. The same is true for a new live-only field inside an entry of
`required_reviewers`, because the script compares these entries as a whole.
Read the `CHANGED` lines of `--check` before you apply. See
`docs/runbooks/ci-architecture.md` → "Repo config drift check (SMA-1026)".

On a fork, first change `REPO` in the script to the name of the fork.

The script also creates the `release` GitHub environment (SMA-745). The
environment allows deployments from the `main` branch only, and has no
required reviewers. The `release-plz` job uses it. The three secrets
`RELEASE_PLZ_APP_CLIENT_ID`, `RELEASE_PLZ_APP_PRIVATE_KEY` and
`CARGO_REGISTRY_TOKEN` are **environment** secrets of `release`. Set them by
hand, because GitHub does not return secret values and the script cannot copy
them. Run the script before the merge of the workflow change. If the
environment does not exist when the workflow first runs, GitHub creates it
without a branch policy. After the rollout, no repository-level copy of these
secrets may exist. A repository-level copy is readable from any branch. Before
you delete the repository-level secrets, run `gh secret list --env release`.
Make sure that it shows all three secrets. See
`docs/runbooks/release-ascend.md`.

There is no drift-check CI job. The next maintainer who runs the script, or
`--check`, finds a difference. This is sufficient, because the script runs
rarely. CI runs only the self-test of the script.

## Releases

Releases are automated by [release-plz](https://release-plz.dev). The contract:

1. **Conventional Commits drive bumps.** See the
   [Conventional Commits](#conventional-commits) section above for the
   type → semver mapping; `<scope>` is informational at release time
   (release-plz attributes by files changed, not by scope).

2. **A rolling release PR.** The `release-plz` workflow runs on every push to
   `main` and maintains one open release PR titled `chore: release v...`. It
   enumerates which crates will bump and to what version, and shows the
   generated `CHANGELOG.md` additions. Reviewers verify, then squash-merge.

3. **Merging the release PR** triggers the workflow's `release-plz-release`
   job, which creates per-crate git tags (`<crate>-v<version>`), GitHub
   releases, and — once Stage 1 lifts `publish = false` — publishes to
   crates.io. The CLI crate (`paigasus-helikon-cli`) is permanently
   `publish = false` because it's a binary, not a library dependency.

4. **Overriding release-plz.** If the proposed bumps are wrong, edit the
   release PR's `Cargo.toml` / `CHANGELOG.md` directly — release-plz
   respects manual edits and won't clobber them on subsequent runs.

5. **Bootstrap commits on release infrastructure.** Any commit that edits
   `release-plz.toml`, `.github/workflows/release-plz.yml`, or every crate's
   `Cargo.toml` simultaneously must use `chore(...)` or `docs(...)` types —
   never `feat`/`fix`. Otherwise release-plz attributes a workspace-wide bump
   to the infrastructure change. See CLAUDE.md for the full rule.

### Authentication

release-plz authenticates as the private paigasusbot GitHub App (ID 3742291)
installation on this repo. The workflow mints a per-job installation token
via `actions/create-github-app-token` from two environment secrets of the
`release` environment (`RELEASE_PLZ_APP_CLIENT_ID`,
`RELEASE_PLZ_APP_PRIVATE_KEY`). The App identity is
listed as a bypass actor in SMA-309's branch-name ruleset, so release-plz's
`release-plz-<timestamp>` branch prefix is permitted.

A fine-grained PAT (with `contents: write` + `pull-requests: write` scoped
to this repo, stored as `RELEASE_PLZ_TOKEN`) is the documented fallback if
the App becomes unavailable. The workflow would be changed to read
`secrets.RELEASE_PLZ_TOKEN` instead of minting an App token.
