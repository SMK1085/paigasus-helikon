# SMA-523 `litellm-it` CI Job Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run the LiteLLM provider's live suite in CI against a keyless, digest-pinned LiteLLM container, as a signal-only job, with a live suite wide enough to be worth running.

**Architecture:** A committed `mock_response` proxy config and seven new `#[ignore]` tests in the existing `tests/live.rs`; a new `litellm-it` job in `integration.yml` that copies `temporal-it`'s skeleton and starts the proxy with `docker run`; documentation in the four places that list the integration jobs.

**Tech Stack:** Rust (tokio, reqwest, futures-util), GitHub Actions, Docker (podman locally), LiteLLM 1.116.0.

**Spec:** `docs/superpowers/specs/2027-01-01-sma-523-litellm-it-ci-job-design.md` — read it first; §4–§6 and §9 hold the exact values and the measurements behind them.

## Global Constraints

- No change under `crates/paigasus-helikon-providers-litellm/src/`. If a live test fails because of a provider defect, **stop and report**; do not change `src/` and do not weaken the assertion.
- No version bump, no `CHANGELOG.md` edit, no change to `.github/rulesets/main-protection-checks.json`.
- No `continue-on-error`, no job-level `if:`, no retry around the suite. The image pull is the only retry.
- Commit subjects: `<type>(<scope>): SMA-523 <lowercase message>`. Allowed scopes here: `workflows`, `providers`, `docs`, `plan`, `specs`. **`providers-litellm` is rejected by a required gate.** Types: `ci`, `test`, `docs` only. `convco` is not installed locally, so nothing checks this for you.
- Every commit message ends with the line `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`.
- Image reference, verbatim: `ghcr.io/berriai/litellm:main-stable@sha256:3da50b8ad7c69c7188b1da1bde3c42f0b60d87abdf4d931a374e916dfc041c31` (LiteLLM 1.116.0, taken 2027-01-01).
- Master key, verbatim: `sk-litellm-it-not-a-secret`.
- Work only in the worktree `/home/agent/dev/paigasus-helikon/.claude/worktrees/sma-523`. Do not push.
- Locally `docker` is podman; bind mounts need `:ro,Z`. On the GitHub runner the mount is plain `:ro`.

## Review Focus

1. Someone removes `#[ignore]` from the live tests → the job must still run them. Pinned by `--include-ignored` (Task 2, step 2 check a).
2. Someone adds a live test that returns early without `gate()` → the guard self-test must go red. Pinned by the `0 passed` check (Task 2, step 2 check b).
3. The suite compiles but the self-test command fails for another reason (a compile error, a missing package) → the self-test must go red, not green. Pinned by the panic-text check (Task 2, step 2 check c).
4. The container starts but the config was not loaded → red before the suite, with the proxy log. Pinned by the `/v1/models` check (Task 2, step 2 check d).
5. Tag routing answers correctly by chance → pinned by five turns each way (Task 1).

---

### Task 1: The proxy config and the wider live suite

**Files:**

- Create: `crates/paigasus-helikon-providers-litellm/tests/fixtures/litellm-it-config.yaml`
- Modify: `crates/paigasus-helikon-providers-litellm/tests/live.rs`
- Modify: `crates/paigasus-helikon-providers-litellm/README.md`

**Interfaces:**

- Produces: the config path above; deployment names `mock-fast`, `mock-ctxwindow`, `mock-ratelimit`, `mock-broken`, `mock-backup`, `mock-tagged`; 8 tests in the `live` test binary, every one of which calls `gate()` first.

- [ ] **Step 1: Write the config.** Spec §5 table, all deployments `model: openai/gpt-4o-mini`, `api_key: fake-key`; the two `mock-tagged` entries carry `tags: ["free"]` and `tags: ["paid"]` **under `litellm_params`**. Settings: `router_settings: {enable_tag_filtering: true}`, `litellm_settings: {drop_params: false}`, `general_settings: {master_key: sk-litellm-it-not-a-secret}`. Header comment: used by the `litellm-it` job and `tests/live.rs`; every deployment is a mock; the master key is a dummy that protects nothing; deployment names are referenced by the tests.

- [ ] **Step 2: Start the local proxy from the committed file.**

```bash
podman rm -f litellm-sma523 2>/dev/null
podman run -d --name litellm-sma523 -p 127.0.0.1:4000:4000 \
  -e LITELLM_LOCAL_MODEL_COST_MAP=True \
  -v "$PWD/crates/paigasus-helikon-providers-litellm/tests/fixtures/litellm-it-config.yaml:/app/config.yaml:ro,Z" \
  ghcr.io/berriai/litellm:main-stable@sha256:3da50b8ad7c69c7188b1da1bde3c42f0b60d87abdf4d931a374e916dfc041c31 \
  --config /app/config.yaml --port 4000
until curl -sf --max-time 5 http://127.0.0.1:4000/health/liveliness >/dev/null; do sleep 2; done
curl -s http://127.0.0.1:4000/v1/models -H 'authorization: Bearer sk-litellm-it-not-a-secret' | grep -c mock-fast
```

Expected: the last line prints `1`. If the container does not boot with `LITELLM_LOCAL_MODEL_COST_MAP=True`, drop the variable, record that in your report, and Task 2 drops it too. (The image is already pulled; the `name:tag@digest` form must resolve without a network pull. If podman rejects that form, report it — Task 2 needs to know.)

- [ ] **Step 3: Write the seven new tests (they fail to compile or fail first).** In `tests/live.rs`, all `#[tokio::test] #[ignore] async fn`, each starting with `let Some(base) = gate() else { return };`:

| Test | Setup | Assertion |
|---|---|---|
| `live_context_window_error_is_classified` | `mock-ctxwindow` | `matches!(err, ModelError::ContextLengthExceeded)` |
| `live_rate_limit_error_is_classified` | `mock-ratelimit` | `matches!(err, ModelError::RateLimited { .. })` |
| `live_server_error_is_classified` | `mock-broken` | `matches!(err, ModelError::Unavailable)` |
| `live_wrong_key_is_refused` | `mock-fast`, `.api_key("sk-wrong-key")` | `matches!(err, ModelError::Refused { .. })` |
| `live_fallback_reaches_the_backup_deployment` | `mock-broken`, `.fallbacks(["mock-backup"])` | joined `TokenDelta` text `== "BACKUP-DEPLOYMENT"`; last event is `Finish` |
| `live_tags_select_the_tagged_deployment` | `mock-tagged`; 5 turns `.tags(["free"])`, then 5 turns `.tags(["paid"])` | every turn's joined text is `FREE-TIER-DEPLOYMENT` / `PAID-TIER-DEPLOYMENT` |
| `live_error_envelope_and_call_id_header` | raw `reqwest::Client` POST to `{base}/chat/completions`, bearer from env `LITELLM_API_KEY` (omit the header if unset), body `{"model":"mock-ctxwindow","stream":true,"messages":[{"role":"user","content":"hi"}]}` | status `400`; `content-type` starts with `application/json`; `body["error"]["code"] == serde_json::json!("400")` (a JSON string); header `x-litellm-call-id` present and non-empty |

Each failing assertion message includes the actual value (`{err:?}` / the text), so a red CI run says what the proxy answered.

Helpers, private to the file:

- `fn builder(base: &str, deployment: &str) -> LiteLlmModelBuilder` (or the equivalent that lets a test add `.fallbacks` / `.tags` / `.api_key` before `build()`; check what `LiteLlmModel::chat` returns and whether the builder type is exported — if it is not nameable, take a closure).
- `async fn run_turn(model: &LiteLlmModel) -> Result<Vec<ModelEvent>, ModelError>` — sends one user message `"say hi"`; returns the first error whether it comes from `invoke()` or from a stream item.
- `fn joined_text(events: &[ModelEvent]) -> String` — concatenates `ModelEvent::TokenDelta { text }`.

The existing test keeps its assertions and its `LITELLM_TEST_MODEL` override; it may use the helpers. `base` may end with or without a slash — the raw test trims a trailing `/`.

- [ ] **Step 4: Update the docs inside `live.rs`.** Module doc: present tense ("the `litellm-it` job in `.github/workflows/integration.yml` sets it"), name the fixture config, say that only the first test honours `LITELLM_TEST_MODEL` and the rest need the fixture's deployments. `gate()`'s skip message: point to `tests/fixtures/litellm-it-config.yaml` and the crate README's "Live suite" section instead of SMA-451 Appendix B. **Keep the panic text unchanged**: it must still contain `HELIKON_REQUIRE_LITELLM=1 but LITELLM_API_BASE` (Task 2 greps for it).

- [ ] **Step 5: Run the suite against the proxy.**

```bash
LITELLM_API_BASE=http://127.0.0.1:4000 LITELLM_API_KEY=sk-litellm-it-not-a-secret HELIKON_REQUIRE_LITELLM=1 \
  cargo test -p paigasus-helikon-providers-litellm --test live -- --include-ignored
```

Expected: `test result: ok. 8 passed; 0 failed`. A failure that is not a mistake in the test → stop and report (Global Constraints).

- [ ] **Step 6: Check the guard and the no-proxy path.**

```bash
HELIKON_REQUIRE_LITELLM=1 cargo test -p paigasus-helikon-providers-litellm --test live -- --include-ignored 2>&1 | grep "test result"
cargo test -p paigasus-helikon-providers-litellm --test live 2>&1 | grep "test result"
```

Expected: first `FAILED. 0 passed; 8 failed`; second `ok. 0 passed; 0 failed; 8 ignored`. (Make sure `LITELLM_API_BASE` is not exported in the shell.)

- [ ] **Step 7: Run the suite 20 times against the same container.**

```bash
for i in $(seq 1 20); do LITELLM_API_BASE=http://127.0.0.1:4000 LITELLM_API_KEY=sk-litellm-it-not-a-secret \
  cargo test -p paigasus-helikon-providers-litellm --test live -- --include-ignored 2>&1 | grep "test result"; done | sort | uniq -c
```

Expected: one line, `20 test result: ok. 8 passed; …` (timings differ, so strip `finished in …` before `uniq`). If any run differs: give the fallback test its own deployment `mock-broken-fallback` in the config, re-run, and report what you saw.

- [ ] **Step 8: README.** Add a `## Live suite` section before `## Limitations`: what the suite is, the `docker run` line for the fixture config (plain Docker form, `:ro`), the `cargo test … -- --include-ignored` line with the three env vars, that `HELIKON_REQUIRE_LITELLM=1` turns a skip into a failure, that only the first test works against an arbitrary proxy, and what the mock rig cannot cover (tool-call `index`, reasoning fields, mid-stream errors).

- [ ] **Step 9: Gates and commit.**

```bash
cargo fmt --all -- --check
cargo clippy -p paigasus-helikon-providers-litellm --all-features --all-targets -- -D warnings
cargo test -p paigasus-helikon-providers-litellm
git add crates/paigasus-helikon-providers-litellm/tests/fixtures/litellm-it-config.yaml \
        crates/paigasus-helikon-providers-litellm/tests/live.rs \
        crates/paigasus-helikon-providers-litellm/README.md
git commit -m "test(providers): SMA-523 widen the litellm live suite for a keyless proxy"
```

`cargo test -p …` includes `tests/fixture_provenance_header`-style lints if the crate has one; a new `.yaml` fixture is outside them, but a red run there is yours to read.

---

### Task 2: The `litellm-it` job

**Files:**

- Modify: `.github/workflows/integration.yml`

**Interfaces:**

- Consumes: the config path, the master key, the panic text and the test count (8) from Task 1; whether `LITELLM_LOCAL_MODEL_COST_MAP=True` survived Task 1 step 2.

- [ ] **Step 1: Add the job after `temporal-it`,** following spec §4 step by step (13 steps; ids `filter`, `decide`, `build`, `pull`, `proxy`, `suite`). Copy the `uses:` lines, SHA pins, trailing version comments and `with:` blocks from `temporal-it` exactly. Decisions the spec leaves to you are fixed here:

  - Job `env`: `HELIKON_REQUIRE_LITELLM: "1"`, `LITELLM_IMAGE` (verbatim from Global Constraints, with the version/date/hand-bumped comment), `LITELLM_MASTER_KEY: sk-litellm-it-not-a-secret` (comment: dummy, must match the fixture config). Above them, the comment that forbids `CARGO_*` / `RUST*` job-level variables and why.
  - Filter name `litellm`; paths from spec §4 step 2.
  - Pull: the 3-attempt loop from `ci.yml`'s "os sandbox probe with a masked /proc" step, adapted; `set -euo pipefail`.
  - Proxy readiness: 60 polls × 2 s; inside the loop, `docker inspect -f '{{.State.Running}}' litellm` not `true` → leave the loop and fail. After liveliness: `curl -sf --max-time 10 -H "Authorization: Bearer ${LITELLM_MASTER_KEY}" http://127.0.0.1:4000/v1/models | grep -q '"mock-fast"'`.
  - Suite step `env`: `LITELLM_API_BASE: http://127.0.0.1:4000`, `LITELLM_API_KEY: ${{ env.LITELLM_MASTER_KEY }}`; the `start` / `set +e` / `status` / `duration_s` shape of `temporal-it`'s suite step.
  - Guard self-test: exactly this logic —

    ```bash
    if out=$(cargo test -p paigasus-helikon-providers-litellm --test live -- --include-ignored 2>&1); then
      printf '%s\n' "$out"
      echo "::error::HELIKON_REQUIRE_LITELLM=1 with no LITELLM_API_BASE must FAIL, but the suite passed."
      exit 1
    fi
    printf '%s\n' "$out"
    case "$out" in *"HELIKON_REQUIRE_LITELLM=1 but LITELLM_API_BASE"*) ;; *)
      echo "::error::the suite failed, but not with the guard's panic — gate() did not cause it."; exit 1 ;; esac
    case "$out" in *"test result: FAILED. 0 passed;"*) ;; *)
      echo "::error::a live test passed with no LITELLM_API_BASE — it does not go through gate()."; exit 1 ;; esac
    echo "guard OK: every live test fails when LITELLM_API_BASE is absent"
    ```

  - Summary: heading `## litellm-it`; lines for event, `build`, `pull`, `proxy`, `suite` outcomes (passed in through step `env` from `steps.<id>.outcome`), suite wall-clock, image reference.
  - Comments carry the *why* in the style of the neighbouring jobs (why `docker run` and not `services:`, why `--include-ignored`, why no rust-cache, why the summary is keyed on `decide`, why a single attempt).
  - Update the workflow's header comment (first lines) and the `schedule:` comment so they name `litellm-it` as the second job that runs nightly.

- [ ] **Step 2: Prove the shell logic locally** (the container from Task 1 must be running). Put the self-test snippet in a scratch file under `/tmp/claude-1001/s/939530369731/scratchpad/` and run it four ways:

  - a. As written, `HELIKON_REQUIRE_LITELLM=1`, no base → exit 0, prints `guard OK`.
  - b. With `LITELLM_API_BASE` and `LITELLM_API_KEY` set → exit 1 with the "must FAIL" error.
  - c. With the package name misspelt in the command → exit 1 with the "not with the guard's panic" error.
  - d. The readiness snippet (with `docker` → `podman`, container name `litellm-sma523`) → succeeds against the running container; with the container stopped (`podman stop litellm-sma523`, then start it again afterwards) → fails within a few seconds, not after 120 s.

  e. Review Focus 2: temporarily add a `#[tokio::test] #[ignore] async fn probe() {}` to `live.rs`, run (a), expect exit 1 with the "does not go through gate()" error, then remove the probe (`git diff --stat` must show no change to `live.rs`).

- [ ] **Step 3: Static checks.**

```bash
python3 -c "import yaml,sys; d=yaml.safe_load(open('.github/workflows/integration.yml')); j=d['jobs']['litellm-it']; assert 'if' not in j and 'continue-on-error' not in j; assert all('continue-on-error' not in s for s in j['steps']); print(len(j['steps']), 'steps')"
bash scripts/check-cargo-profile-env-sync.sh
bash scripts/check-cargo-profile-env-sync-selftest.sh
command -v actionlint && actionlint .github/workflows/integration.yml || echo "actionlint not installed"
grep -c litellm .github/rulesets/main-protection-checks.json
```

Expected: the step count prints; both scripts exit 0; the last line prints `0`. Also confirm by eye that every step after `decide` has a step-level `if:` and that only the "nothing to run" step uses `!= 'true'`.

- [ ] **Step 4: Commit.**

```bash
git add .github/workflows/integration.yml
git commit -m "ci(workflows): SMA-523 add a signal-only litellm-it job"
```

---

### Task 3: Documentation

**Files:**

- Modify: `CLAUDE.md` (the `integration.yml` paragraph in "CI"; the "These pins are hand-bumped" list)
- Modify: `CONTRIBUTING.md` (the live-suites paragraph that mentions `temporal-it`, near line 296)
- Modify: `docs/runbooks/ci-architecture.md` ("integration.yml — the signal-only tier")

- [ ] **Step 1: `CLAUDE.md`.** Add `litellm-it` to the list of signal-only jobs; add "`LITELLM_IMAGE` in `integration.yml`" to the hand-bumped pins list. Two small edits; keep the sentences' existing style.

- [ ] **Step 2: `CONTRIBUTING.md`.** In the live-suites paragraph, add the LiteLLM suite: the job name, that it needs no key (a `mock_response` proxy), `HELIKON_REQUIRE_LITELLM=1`, and a pointer to the crate README's "Live suite" section. Grep the file for any other list of the integration jobs or of hand-bumped pins and bring those into line.

- [ ] **Step 3: `ci-architecture.md`.** "three signal-only jobs" → four, with `litellm-it` named; the sentence on which jobs use step-level guards; a new paragraph for `litellm-it` covering: the keyless rig and what it can and cannot cover; `docker run` not `services:`; the digest pin and how to bump it (pull `main-stable`, read the index digest, run the suite locally per the README, update `LITELLM_IMAGE` and its comment in one PR — and that a changed digest under the same tag is expected here, unlike a checksum mismatch); `--include-ignored`; the three-condition guard self-test; no rust-cache; nightly participation and its single reason; how to read the summary for promotion (spec §4 "Reading the record"); the promotion bar. Grep the runbook for other places that enumerate the integration jobs (for example the cache-inventory notes that mention `temporal-it`) and add `litellm-it` only where the statement is also true of it.

- [ ] **Step 4: Check and commit.**

```bash
grep -rn "litellm-it" CLAUDE.md CONTRIBUTING.md docs/runbooks/ci-architecture.md | wc -l
bash scripts/check-book-sync.sh
bash scripts/check-markdownlint-config.sh
git add CLAUDE.md CONTRIBUTING.md docs/runbooks/ci-architecture.md
git commit -m "docs(docs): SMA-523 document the litellm-it job and its image pin"
```

`npx` is not installed on this machine, so `markdownlint-cli2` runs in CI only. Follow the surrounding files' conventions by hand: the three files use one long line per paragraph (no hard wrap), `-` bullets, fenced blocks with a language.

---

## After the tasks

- `git log --format=%s origin/main..HEAD` — every subject matches the allowed types and scopes in Global Constraints.
- `cargo fmt --all -- --check` and `cargo clippy --workspace --all-features --all-targets -- -D warnings` (the pre-push hook runs both).
- Remove the local container when the whole pipeline is finished, not before: later review stages may re-run the suite.
