# SMA-523 — a signal-only `litellm-it` CI job on a keyless LiteLLM container

- **Issue:** [SMA-523](https://linear.app/smaschek/issue/SMA-523/add-a-signal-only-litellm-it-ci-job-using-a-keyless-litellm-container)
- **Follows:** SMA-451 (`docs/superpowers/specs/2026-08-16-sma-451-litellm-provider-design.md`, §14.1 and Appendix B)
- **Date:** 2027-01-01
- **Verified against:** LiteLLM `1.116.0`, `ghcr.io/berriai/litellm:main-stable` as of 2027-01-01,
  image index digest `sha256:3da50b8ad7c69c7188b1da1bde3c42f0b60d87abdf4d931a374e916dfc041c31`
  (linux/amd64 manifest `sha256:afa959225e1c24d7a097649f98f4534038826a63bba161948be6091056867db3`),
  run locally with podman 5.7.0 on x86_64. Evidence in §9.

## 1. Intent

The LiteLLM provider's wiremock tests assert what we think the proxy's wire
format is. SMA-451's throwaway rig showed that real traffic disagrees in ways
that a design pass and an adversarial review both missed (usage in a trailing
chunk after `finish_reason`; `error.code` is the HTTP status as a string). The
rig needed no upstream credential: `mock_response` deployments with
`api_key: fake-key` serve real streaming SSE, real router fallbacks and real
LiteLLM error envelopes.

This change makes that rig a CI job, so the provider is checked against a real
proxy on every relevant PR and every night, and widens the live suite so the
job asserts more than one ordering fact.

## 2. Goals, non-goals, anti-goals

**Goals**

- A `litellm-it` job in `.github/workflows/integration.yml` that boots a
  digest-pinned LiteLLM container with a committed `mock_response` config and
  runs `crates/paigasus-helikon-providers-litellm/tests/live.rs` against it.
- A live suite that covers, through the provider's public API: streaming
  order, error classification for three error classes, a bad credential, a
  router fallback, and tag routing; plus one raw-wire test of the error
  envelope and the `x-litellm-call-id` header.
- A run that did not reach the proxy, or that executed no test, is red.
- A flake record (job summary) that a later promotion decision can read.

**Non-goals**

- Promotion to a required check. The bar stays that of `temporal-it`: at least
  20 executed runs with at most 1 flake, or 30 consecutive green nightlies.
  `.github/rulesets/main-protection-checks.json` and CONTRIBUTING.md's
  required-contexts table do not change.
- Anything that needs a real backend: streaming tool-call `index`, the
  reasoning-field name, true mid-stream error frames (SMA-451 §17). Brain
  records that `mock_response` ignores `tools` on the streaming path.
- Any change to the provider's `src/`. If a new live test shows a provider
  defect, work stops and Sven decides (see §8).
- Automatic tracking of the image digest. It is a hand-bumped pin.

**Anti-goals**

- `continue-on-error`, a job-level `if:`, or a retry loop around the suite.
  Each one removes the signal the job exists to give.
- A floating image tag. `main-stable` moved from 1.97.0 to 1.116.0 between
  SMA-451 and today; an unpinned job would change under us with no commit.

## 3. Approaches

| # | Approach | Trade-off | Verdict |
|---|---|---|---|
| A | `docker run` in a step, by digest, config bind-mounted | Step-level guard works; config file is a normal repo file; logs are a `docker logs` away | **Chosen** |
| B | A `services:` container | Starts before any step, so the path filter cannot skip it, and it takes no bind-mounted config or `--config` argument without a custom image | Rejected |
| C | `pip install litellm[proxy]` on the runner | No container, but a pinned Python dependency tree with no lockfile here, slower, and not the artefact operators run | Rejected |

Scope was the other decision. Sven chose "job plus a wider suite" over "job
only" and "job now, tests later" (2027-01-01).

## 4. The job

New job `litellm-it` in `integration.yml`, after `temporal-it`. It copies
`temporal-it`'s skeleton; the differences are listed.

- `runs-on: ubuntu-latest`, `timeout-minutes: 20`.
- Job `env`:
  - `HELIKON_REQUIRE_LITELLM: "1"`.
  - `LITELLM_IMAGE: ghcr.io/berriai/litellm:main-stable@sha256:3da50b8a…c31`
    (the full index digest from the header of this document; the
    `name:tag@digest` form `ci.yml` already uses, so the source tag is
    visible and the digest is what is pulled), with a comment that gives the
    LiteLLM version and the date, and says it is hand-bumped.
  - A comment above the job `env` says not to add a `CARGO_*` or `RUST*`
    variable here: `scripts/check-cargo-profile-env-sync.sh` reads job-level
    env in every job of a workflow that uses rust-cache, and such a variable
    turns `fmt` red.
- Steps, in order. Every step after `decide` has
  `if: steps.decide.outputs.run == 'true'` unless noted.
  1. `actions/checkout`, same SHA pin and `persist-credentials: false` as the
     other jobs.
  2. `dorny/paths-filter` (event-guarded as in `temporal-it`), filter
     `litellm`:
     `crates/paigasus-helikon-providers-litellm/**`,
     `crates/paigasus-helikon-core/src/**`,
     `crates/paigasus-helikon-core/Cargo.toml`, `Cargo.toml`, `Cargo.lock`,
     `.github/workflows/integration.yml`.
  3. `decide`: `workflow_dispatch` and `schedule` give `run=true`; otherwise
     the filter result. The job takes part in the nightly cron for one
     reason: the promotion bar counts nightlies. The image is pinned, so the
     nightly is not expected to find upstream drift; a digest bump is a PR
     that touches `integration.yml` and so runs the job itself.
  4. A "nothing to run" echo when `run != 'true'`.
  5. `dtolnay/rust-toolchain` at the existing SHA, `toolchain: stable`.
  6. **No `Swatinem/rust-cache` step.** Same call as `os-sandbox-arm`: a cold
     build of one provider crate's tests is acceptable for a non-required
     job, and the Actions cache budget is fixed (SMA-618). No rust-cache
     site is added, so the site checks of
     `scripts/check-cargo-profile-env-sync.sh` have nothing new to read.
  7. **Build the suite** (`id: build`):
     `cargo test -p paigasus-helikon-providers-litellm --test live --no-run`.
     A compile error is then a red build step, not a red suite, and the
     suite's wall-clock is test time only.
  8. **Pull the image** (`id: pull`): `docker pull "$LITELLM_IMAGE"`, up to 3
     attempts with a pause, as `ci.yml` does for its service images. A
     registry hiccup is not a fact about LiteLLM. This is the only retry in
     the job.
  9. **Start the proxy** (`id: proxy`):
     `docker run -d --pull=never --name litellm -p 127.0.0.1:4000:4000 -e LITELLM_LOCAL_MODEL_COST_MAP=True -v "${GITHUB_WORKSPACE}/crates/paigasus-helikon-providers-litellm/tests/fixtures/litellm-it-config.yaml:/app/config.yaml:ro" "$LITELLM_IMAGE" --config /app/config.yaml --port 4000`.
     `LITELLM_LOCAL_MODEL_COST_MAP=True` stops the proxy from fetching its
     model cost map from the network at startup, so a pinned image behaves
     the same every run (the implementer confirms the container boots with
     it; if the variable is not honoured on this image, drop it and say so).
     Then poll `http://127.0.0.1:4000/health/liveliness` with
     `curl -sf --max-time 5` every 2 s for up to 60 polls, leaving the loop at
     once if the container has exited. After liveliness, one request to
     `/v1/models` with the master key must list `mock-fast`: liveliness says
     the process is up, the model list says the config was loaded. On any
     failure: `::error::`, `docker logs litellm`, exit 1. (Measured locally:
     alive 16–18 s after start; `/v1/models` lists the deployments.)
  10. **Run the suite** (`id: suite`, `timeout-minutes: 10`), step `env`
     `LITELLM_API_BASE: http://127.0.0.1:4000` and
     `LITELLM_API_KEY: <the config's dummy master key>`:
     `cargo test -p paigasus-helikon-providers-litellm --test live -- --include-ignored`.
     One attempt. Writes `duration_s` to `$GITHUB_OUTPUT` as `temporal-it`
     does.
     `--include-ignored`, not `--ignored`: with `--ignored`, a later edit
     that removes `#[ignore]` from the tests makes the step run zero tests
     and pass.
  11. **Self-test the guard.** Runs the same command without
      `LITELLM_API_BASE` (it is scoped to step 10). The step passes only if
      all three hold: the command fails; the `test result:` line reports
      `0 passed`; and the guard's panic text
      `HELIKON_REQUIRE_LITELLM=1 but LITELLM_API_BASE` appears once for each
      failed test (added after the local CodeRabbit review: a single match
      would let one test that fails for another reason borrow the text of
      the others). The `0 passed` condition means
      **every** test must go through `gate()`: a test added later that
      returns early without it would pass here and turn this step red. Both
      checks go beyond `temporal-it`'s version, which accepts a failure for
      any reason. The output is captured with `if out=$(… 2>&1)` and then
      printed; no pipe into `tee` or `grep`, because the default `run:` shell
      has no `pipefail` and a pipe would hide cargo's exit status.
  12. **Job summary** (`if: always() && steps.decide.outputs.run == 'true'`):
      event, the outcomes of `build`, `pull`, `proxy`, `suite` and `guard`, the suite
      wall-clock, and the image reference. It is keyed on `decide`, not on
      the suite, because this suite is deterministic mocks: the likeliest red
      is a failed pull or a slow start, and those runs must leave a record
      too.
  13. **Dump the proxy log**
      (`if: always() && (steps.proxy.outcome == 'failure' || steps.suite.outcome == 'failure')`):
      `docker logs litellm`, tolerant of a missing container.
- **Reading the record for promotion.** An "executed run" is one where the
  `suite` step ran, that is, its outcome is `success` or `failure`. A
  path-filtered run is green and counts for nothing. A run that stopped at
  `build`, `pull` or `proxy` is an infrastructure failure: it is in the
  summary, but it is not an executed run, so it is in neither the numerator
  nor the denominator of the bar (20 failed pulls are not "20 executed runs
  with no flake"). A red `suite` step is a flake or a finding and counts
  against the "at most 1 flake" bar. An executed run is green only if the
  `guard` step passed too. (My call, tightened after the CodeRabbit review of
  the PR; Sven can overrule it at promotion time.)
- `127.0.0.1`, not `localhost`, for the same dual-stack reason as
  `temporal-it`.
- No new permissions. The image is public on ghcr.io; no login step.
- The workflow's header comment and the cron comment ("Only temporal-it runs
  on this event") are brought into line.

## 5. The proxy config

Committed at
`crates/paigasus-helikon-providers-litellm/tests/fixtures/litellm-it-config.yaml`,
next to the suite that depends on its deployment names. A header comment says
what it is for, that every deployment is a mock, and that the master key is a
dummy that protects nothing.

| `model_name` | `mock_response` | Used for |
|---|---|---|
| `mock-fast` | `Hello from the mock backend.` | streaming order |
| `mock-ctxwindow` | `litellm.ContextWindowExceededError` | HTTP 400 |
| `mock-ratelimit` | `litellm.RateLimitError` | HTTP 429 |
| `mock-broken` | `litellm.InternalServerError` | HTTP 500, and the fallback source |
| `mock-backup` | `BACKUP-DEPLOYMENT` | the fallback target |
| `mock-tagged` (tags `["free"]`) | `FREE-TIER-DEPLOYMENT` | tag routing |
| `mock-tagged` (tags `["paid"]`) | `PAID-TIER-DEPLOYMENT` | tag routing |

All use `model: openai/gpt-4o-mini` and `api_key: fake-key`. Settings:
`router_settings.enable_tag_filtering: true`,
`litellm_settings.drop_params: false`,
`general_settings.master_key: sk-litellm-it-not-a-secret`.

A master key is set so that the proxy enforces auth and the bad-credential
test means something. No database is configured.

The file is part of the crate's package on crates.io, like the other fixtures.
That is accepted: it holds no secret.

## 6. The live suite

`tests/live.rs` keeps `gate()` and the existing test unchanged in behavior.
Every test stays `#[ignore]`, so `cargo test` without a proxy is unaffected.
The module doc changes from "SMA-523's CI job will set it" to the present
tense and names the config file and the `litellm-it` job.

Shared helpers in the file: build a model for a deployment name (base from
`gate()`, key from the ambient env as today), send one user message, and
collect either the event list or the first `ModelError`, whether it comes from
`invoke()` itself or from the stream.

| Test | Deployment | Asserts |
|---|---|---|
| `live_streaming_turn_ends_with_finish_after_usage` (existing) | `LITELLM_TEST_MODEL` or `mock-fast` | `Finish` is last; a `Usage` event exists |
| `live_context_window_error_is_classified` | `mock-ctxwindow` | `ModelError::ContextLengthExceeded` |
| `live_rate_limit_error_is_classified` | `mock-ratelimit` | `ModelError::RateLimited { .. }` |
| `live_server_error_is_classified` | `mock-broken` | `ModelError::Unavailable` |
| `live_wrong_key_is_refused` | `mock-fast`, `.api_key("sk-wrong-key")` | `ModelError::Refused { .. }` (HTTP 401 on 1.116.0, §9) |
| `live_fallback_reaches_the_backup_deployment` | `mock-broken`, `.fallbacks(["mock-backup"])` | the joined text is `BACKUP-DEPLOYMENT`; `Finish` is last |
| `live_tags_select_the_tagged_deployment` | `mock-tagged` | 5 turns with `.tags(["free"])` all give `FREE-TIER-DEPLOYMENT`; 5 with `.tags(["paid"])` all give `PAID-TIER-DEPLOYMENT` |
| `live_error_envelope_and_call_id_header` | `mock-ctxwindow`, raw `reqwest` POST with `stream: true` | status 400; `content-type` starts with `application/json`; `error.code` is the JSON **string** `"400"`; an `x-litellm-call-id` header is present |

Notes:

- Tag routing is repeated five times each way because one correct answer from
  a two-deployment group is a coin toss if filtering is not applied.
- The raw-wire test is the only one that bypasses the provider. It exists
  because the provider deliberately does not expose response headers as typed
  API (SMA-451 D5), and because "`code` is a string" is the exact fact SMA-451
  got wrong. It reads `LITELLM_API_KEY` from the env for its bearer header.
  `reqwest` is already a dev-dependency.
- Only the first test honours `LITELLM_TEST_MODEL`. The others need the
  fixture config's deployments. The module doc and the crate README say so:
  a person who points the suite at their own proxy runs the first test by
  name.
- The default parallel test threads are kept. The tests only read the
  process environment. The proxy's router is shared state, and `mock-broken`
  is used by two tests, so a deployment cooldown after a 500 could in
  principle change what the next caller sees. Measured in §9: 12 sequential
  and 16 concurrent calls showed no such effect on this image. As the last
  check before the PR, the implementer runs the whole suite 20 times against
  one container and records the result; if any run differs, the fallback
  test gets its own broken deployment.
- `.api_key("sk-wrong-key")` is a sound bad-credential test despite the
  builder's env fallback: an explicit non-blank key wins
  (`src/builder.rs`, the fallback applies only when no auth was set), and if
  the explicit key were ignored the env key would succeed and the test would
  fail.
- The exact `ModelError` variant for each case was read from
  `src/error.rs`; §9 records the wire responses behind them. The
  context-window case is decided by the error `message`, not by the status
  or `type`.
- The skip message in `gate()` points to SMA-451's Appendix B today. It is
  changed to name the fixture config and the crate README's "Live suite"
  section.

## 7. Documentation

- `CLAUDE.md`: the `integration.yml` sentence gains `litellm-it`; the
  hand-bumped pins list gains `LITELLM_IMAGE` in `integration.yml`.
- `CONTRIBUTING.md` (the live-suites paragraph near line 296): add
  `litellm-it` and `HELIKON_REQUIRE_LITELLM=1`.
- `docs/runbooks/ci-architecture.md` → "integration.yml — the signal-only
  tier": four jobs, a paragraph on `litellm-it` (keyless rig, digest pin and
  how to bump it, `--include-ignored`, the stricter guard self-test, no
  rust-cache, what the rig cannot cover, the promotion bar).
- `crates/paigasus-helikon-providers-litellm/README.md`: a short "Live suite"
  section with the local `docker run` and `cargo test` commands.
- No mdBook change: nothing user-facing changes. No facade or root README
  change: no public surface changes.
- The SMA-451 design document is history and is not edited.

## 8. Release and process constraints

- No version is hand-bumped. Commits are `ci(...)`, `test(...)` and
  `docs(...)`; none is `feat` or `fix`.
- **`providers-litellm` is not an allowed scope** (`.versionrc` `scopeRegex`
  and `pr-title.yml` list `providers`, `providers-openai` and
  `providers-anthropic` only), and both `commits` and `pr-title` are required
  gates. Scopes for this branch: `ci(workflows)` for the job,
  `test(providers)` for the suite and fixture, `docs(specs)` / `docs(plan)` /
  `docs(docs)` / `docs(readme)` / `docs(claude)` / `docs(contributing)` for
  documents. The PR title is
  `ci(workflows): SMA-523 add a signal-only litellm-it job`.
- `convco` is not installed on this machine and the worktree's `commit-msg`
  hook does not run it, so nothing local rejects a bad scope. Before the
  push, every commit subject on the branch is checked by hand against the
  `scopeRegex`.
- The test and fixture files are inside a published crate, so release-plz may
  propose a patch release of `paigasus-helikon-providers-litellm`. That is the
  normal flow and needs no action in this PR.
- GitHub Actions used are the ones already pinned in the file; no new action.
- If a new live test fails against the pinned image because of a provider
  defect, stop and report it to Sven instead of changing `src/` or weakening
  the assertion. This is the only rule for that case; `#[ignore]` cannot
  park such a test, because the job runs with `--include-ignored`.

## 9. Evidence (2027-01-01, LiteLLM 1.116.0, local podman)

Config of §5 with master key `sk-probe-1234`.

| Probe | Result |
|---|---|
| `/health/liveliness` | 200 `"I'm alive!"`, 16–18 s after `run` |
| Existing live test, `LITELLM_API_KEY` set | passed (0.66 s) |
| Existing live test, `HELIKON_REQUIRE_LITELLM=1`, no base | failed with the guard's panic text |
| No `Authorization` header | HTTP 401 |
| `mock-ctxwindow`, `stream: true` | HTTP 400, `application/json`, `"type":"invalid_request_error"`, `"code":"400"`, `x-litellm-call-id` present |
| `mock-ratelimit`, `stream: true` | HTTP 429, `"type":"throttling_error"`, `"code":"429"` |
| `mock-broken`, `stream: true` | HTTP 500, `"type":"internal_server_error"`, `"code":"500"` |
| `mock-broken` + `fallbacks: ["mock-backup"]` | HTTP 200, content `BACKUP-DEPLOYMENT`, `x-litellm-attempted-fallbacks: 1` |
| `mock-tagged` + `metadata.tags: ["free"]` / `["paid"]` | `FREE-TIER-DEPLOYMENT` / `PAID-TIER-DEPLOYMENT` (one request each) |
| Wrong key (`Bearer sk-wrong-key`), `stream: true` | HTTP 401, `"type":"auth_error"`, `"code":"401"`, message `Authentication Error, Invalid proxy server token passed. …` |
| `mock-broken` + `fallbacks`, `stream: true`, `include_usage` | HTTP 200 `text/event-stream`; content chunks join to `BACKUP-DEPLOYMENT`; then `finish_reason: stop`; then a separate usage chunk; then `[DONE]` |
| `mock-tagged` + tags, `stream: true`, 3 requests each way | correct deployment 6 of 6 |
| `mock-ratelimit` wall-clock | about 4.5 s (the proxy retries server-side before it answers 429) |
| `mock-broken` 12 times in sequence | 500 every time (no cooldown 429) |
| 8 × `mock-broken` and 8 × `mock-broken` + `fallbacks`, concurrent | 8 × 500 and 8 × 200 |
| `/v1/models` with the master key | lists every deployment of the config |

Full messages behind the three error classes: the 400 is
`litellm.ContextWindowExceededError: litellm.BadRequestError: this is a mock context window exceeded error …`;
the 429 is `litellm.RateLimitError: this is a mock rate limit error …`; the
500 is `litellm.InternalServerError: this is a mock internal server error …`.
None carried `provider_specific_fields`.

One observation outside this change: `type` was `null` for the 400 and 500
cases on 1.97.0 (SMA-451 §10.1) and is populated on 1.116.0. The provider's
classification does not depend on it for these cases, but a comment in
`src/error.rs` describes the old behavior. Proposed as a follow-up ticket at
GATE 1; not touched here.

Not yet measured, and left to the implementer: the same cases through the
provider (the probes above were curl), `LITELLM_LOCAL_MODEL_COST_MAP=True` on
this image, and whether GitHub's `ubuntu-latest` Docker accepts the same
`run` line (podman was used locally; no SELinux `:Z` flag is needed on the
runner). The first PR run settles the last one.

## 9.1 Adversarial challenge changelog (2027-01-01)

Verdict: **approve with changes**. Folded in:

- BLOCKER — disallowed commit scope `providers-litellm` (§8; the spec commit
  was reworded).
- MAJOR — the summary skipped infrastructure failures (§4 steps 8, 9, 12 and
  "Reading the record").
- MAJOR — the guard self-test passed if only one test hit the guard (§4
  step 11, `0 passed`).
- MAJOR — the wrong-key case was unprobed, and the spec gave two rules for a
  failing test (§9 row; §2 and §8 now give one rule).
- MAJOR — parallel safety argued from the process env only (§6, §9 rows, the
  20-run check). The suggested `disable_cooldowns` / `num_retries: 0` config
  was **not** adopted: the measurement shows no cooldown effect, and the
  config should stay close to what operators run.
- MINOR, adopted — `message` in the evidence; nightly rationale; a separate
  build step; shell, mount-path and curl details; a config-loaded check after
  liveliness; the local cost map; the env-sync comment; the stale skip
  message; `name:tag@digest`.

Rejected:

- MINOR — assert text inside `Refused.reason` for the wrong key. The test
  already fails if the explicit key is ignored (§6), and message wording is
  the least stable part of the envelope.
- No `.gitattributes` rule for the YAML fixture (the challenger agreed:
  nothing parses it byte for byte).

## 10. Acceptance

- `litellm-it` appears in the PR's checks and is green, with the suite step
  reporting 8 tests passed and the guard self-test reporting 0 passed, 8
  failed.
- `cargo test -p paigasus-helikon-providers-litellm` without a proxy is
  unchanged: the live tests are ignored.
- `main-protection-checks.json` is untouched, and the job has no
  `continue-on-error` and no job-level `if:`.
- The CI gates in `CLAUDE.md` that the change can affect pass locally:
  `cargo fmt`, `cargo clippy --all-targets`, `npx markdownlint-cli2`,
  `bash scripts/check-cargo-profile-env-sync.sh`.
