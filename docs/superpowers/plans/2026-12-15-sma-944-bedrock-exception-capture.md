# SMA-944 Bedrock exception capture record Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Record the negative SMA-944 probe result with a reusable capture script, a runbook and corrected doc comments.

**Architecture:** Docs-only. One Python probe script under `docs/superpowers/probes/`, one runbook under `docs/runbooks/`, doc-comment edits in the unpublished `provider-stream-conformance` test crate, and one link in `CONTRIBUTING.md`.

**Tech Stack:** Python 3 with botocore (run through `uv`), Markdown, Rust doc comments.

**Spec:** `docs/superpowers/specs/2026-12-15-sma-944-bedrock-exception-capture-design.md`

## Global Constraints

- No edit to any file under `crates/`, including comments.
- No credential, account ID, ARN, email or request ID in the repo, in Linear or in a transcript.
- The runbook reports what happened. A probable cause is marked "probable".
- Tables use `| --- |` separators (MD060 `compact`). Every fence has a language (MD040).
- Commit scopes from `.versionrc`: `docs(docs)`, `docs(contributing)`, `docs(providers)`, `docs(plan)`.
- Write in ASD-STE100 Simplified Technical English.

## Review Focus

1. A session token expires during a burst: the smoke call must fail first and the script must stop with a clear message, not record 20 failures as a provider result.
2. A response that is not an eventstream (HTTP 4xx JSON): the reader must not crash; it prints the status and that the body is not frames.
3. An exception frame with no `:event-type`: the reader prints all its headers (the reason the script exists).
4. An output file that holds account data: the runbook grep catches `arn:`, 12-digit runs, `@`, `AKIA`, `ASIA`, `x-amzn-requestid`.
5. A worktree markdownlint run that lints 0 files: every lint step names explicit paths and checks the file count.

---

### Task 1: The capture script

**Files:**
- Create: `docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py`

**Interfaces:**
- Produces: CLI `python -I <script> <model-id> <request.json> <count>`; env `AWS_PROFILE` (default `maip-dev-admin`), `AWS_REGION` (default `eu-central-1`), `PROBE_OUT` (default: a new private temp directory). Per call it writes `r<i>.raw` and `r<i>.meta.json` (`time`, `code`, `content-type` only; no other response headers) and prints one summary line plus the headers of every frame that is not a `contentBlockDelta` event.

- [ ] **Step 1: Write the script.** Start from the 2026-12-15 scratchpad `capture.py` (SigV4Auth, URL with the model ID quoted with `safe=''`, threads). Add: `os.umask(0o077)`; one smoke call (`{"messages":[{"role":"user","content":[{"text":"Say hi."}]}],"inferenceConfig":{"maxTokens":16}}`) that must return HTTP 200 with a `messageStop` frame, else exit 2 before the burst; a reader built on `botocore.eventstream.EventStreamBuffer` that prints `headers` and the sorted payload keys (not values) for each non-`contentBlockDelta` frame, and a count of `:message-type` values per call; for a non-eventstream body print `not eventstream, <n> bytes` and do not print the body. Module docstring: purpose, usage, the SMA-944 record link, and "never prints credentials, response headers or error bodies".
- [ ] **Step 2: Run it once.** `uv run -q --no-project --with botocore python -I docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py eu.mistral.pixtral-large-2502-v1:0 <scratchpad>/ok.json 1` with `PROBE_OUT` in the scratchpad. Expected: the smoke line, then `r1: 200`, frame headers for `messageStart`, `contentBlockStop`, `messageStop`, `metadata`, and `message-types {'event': N}`. Record the botocore version from `uv run -q --no-project --with botocore python -I -c "import botocore; print(botocore.__version__)"`.
- [ ] **Step 3: Commit** `docs(docs): SMA-944 add the bedrock stream capture script`.

### Task 2: The runbook and the CONTRIBUTING link

**Files:**
- Create: `docs/runbooks/bedrock-live-capture.md`
- Modify: `CONTRIBUTING.md` ("Wire-format fixtures", after rule 5)

- [ ] **Step 1: Write the runbook.** Sections, in this order: purpose; how to run (credentials from the profile through botocore, the `uv` command, the botocore version from Task 1); reading the output (and that `decode_frames` panics on a frame without `:event-type`); why not curl (the spec's curl fact, cause marked probable; SMA-860 history); "Before you commit a capture" (the spec's four rules, with the grep command `grep -E -n 'arn:|[0-9]{12}|@|AKIA|ASIA|x-amzn-requestid' <files>`); "Record: 2026-12-15 (SMA-944)" with the spec's probe table, prompt, quotas, observed facts and token counts; "Prior rounds" (SMA-860, SMA-873, SMA-876, SMA-881).
- [ ] **Step 2: Add the link.** One sentence after rule 5: Bedrock live captures, and the steps to remove account data before a capture is committed, are in `docs/runbooks/bedrock-live-capture.md`.
- [ ] **Step 3: Lint.** `npx markdownlint-cli2 docs/runbooks/bedrock-live-capture.md CONTRIBUTING.md`. Expected: "Linting: 2 file(s)" and "0 error(s)".
- [ ] **Step 4: Commit** `docs(docs): SMA-944 add the bedrock live capture runbook` (include `CONTRIBUTING.md`, or commit it separately as `docs(contributing): ...`).

### Task 3: Doc comments in the conformance crate

**Files:**
- Modify: `tests/provider-stream-conformance/src/eventstream.rs` (`decode_frames` `# Panics`; `exception_frame` first paragraph)
- Modify: `tests/provider-stream-conformance/tests/conformance.rs` (`bedrock` module doc, `# Fixture provenance`)

- [ ] **Step 1: Edit.** `exception_frame`: "HAND-AUTHORED. A live attempt on 2026-12-15 (SMA-944) did not produce a Bedrock exception frame; see `docs/runbooks/bedrock-live-capture.md`." Change `aws-sdk-bedrockruntime-1.160.0` to "1.160.0 (the version at SMA-940)". `decode_frames` `# Panics`: add "if a frame has no `:event-type` header (an exception frame has none)". `conformance.rs`: one sentence that the live capture method is in the runbook.
- [ ] **Step 2: Verify.** `RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-provider-stream-conformance --no-deps`, `cargo test -p paigasus-helikon-provider-stream-conformance`, `cargo fmt --all -- --check`. Expected: all clean.
- [ ] **Step 3: Commit** `docs(providers): SMA-944 point the exception frame docs at the capture record`.

### Task 4: Final checks

- [ ] **Step 1:** `git diff origin/main --name-only` shows no path under `crates/`.
- [ ] **Step 2:** `git diff origin/main | grep -E -n 'arn:|[0-9]{12}|AKIA|ASIA|x-amzn-requestid'` gives no account data (review each hit).
- [ ] **Step 3:** Commit this plan as `docs(plan): SMA-944 add the implementation plan`.
