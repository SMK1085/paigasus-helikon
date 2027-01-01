# paigasus-helikon-runtime-temporal

Durable [Temporal](https://temporal.io)-backed runtime for the [Paigasus Helikon](https://github.com/SMK1085/paigasus-helikon) AI SDK — a Rust SDK for building AI agents. `TemporalRunner` implements [`paigasus-helikon-core`](https://crates.io/crates/paigasus-helikon-core)'s `Runner` trait, making agent runs resilient to worker crashes: the workflow executes as a deterministic Temporal workflow, activities are replayed from history on resumption, and a crash mid-run resumes from the last completed activity.

## Install

```bash
cargo add paigasus-helikon-runtime-temporal
```

Most users enable the `runtime-temporal` feature on the [`paigasus-helikon`](https://crates.io/crates/paigasus-helikon) facade instead, which re-exports this crate as `paigasus_helikon::runtime_temporal`:

```bash
cargo add paigasus-helikon --features runtime-temporal
```

The crate does not need a system `protoc`. It compiles the Temporal protobuf definitions with [`protox`](https://crates.io/crates/protox), a protobuf compiler in pure Rust, through the `vendored-protox` feature of `temporalio-client`.

## Quick start

Start a local Temporal dev server:

```bash
temporal server start-dev
```

> **Requires `temporalio-client` 1.x.** This crate takes a connected
> `temporalio_client::Client` in its public API, so your crate must depend on the
> same major: `cargo add temporalio-client@1`. A mismatched major surfaces as an
> opaque type mismatch on `TemporalAgentWorker::client` / `TemporalRunner::new`.

**Worker side** — register your agent(s) and serve activities (`my_model` is any `Model` impl, e.g. an OpenAI/Anthropic provider crate's model; compile-checked versions of both snippets live in the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal)):

```rust,ignore
use std::sync::Arc;

use paigasus_helikon_core::LlmAgent;
use paigasus_helikon_runtime_temporal::worker::TemporalAgentWorker;
use temporalio_client::{Client, ClientOptions, Connection, ConnectionOptions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Connect to the Temporal server (`temporal server start-dev` locally).
    let target = url::Url::parse("http://localhost:7233")?;
    let connection = Connection::connect(ConnectionOptions::new(target).build()).await?;
    let client = Client::new(connection, ClientOptions::new("default").build())?;

    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("assistant")
            .model(my_model)
            .build(),
    );

    // Registration fails fast on hooks/guardrails/handoffs (v0 constraint).
    TemporalAgentWorker::builder::<()>()
        .task_queue("helikon-agents")
        .client(client)
        .with_ctx(|| ())
        .register(agent)?
        .build()?
        .run() // serves the task queue until shutdown
        .await?;
    Ok(())
}
```

**Client side** — run your agent through the durable runtime (the run executes on the worker; the runner needs the agent definition only for its name and session semantics):

```rust,ignore
use paigasus_helikon_core::{AgentInput, LlmAgent, RunConfig, RunContext, Runner};
use paigasus_helikon_runtime_temporal::runner::{TemporalRunner, TemporalRunnerConfig};
use temporalio_client::{Client, ClientOptions, Connection, ConnectionOptions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target = url::Url::parse("http://localhost:7233")?;
    let connection = Connection::connect(ConnectionOptions::new(target).build()).await?;
    let client = Client::new(connection, ClientOptions::new("default").build())?;

    let agent = LlmAgent::builder::<()>()
        .name("assistant")
        .model(my_model)
        .build();

    let runner = TemporalRunner::new(client, TemporalRunnerConfig::new("helikon-agents"));
    let result = runner
        .run(
            &agent,
            RunContext::ephemeral(()),
            AgentInput::from_user_text("What can you help with?"),
            RunConfig::default(),
        )
        .await?;

    println!("Agent output: {}", result.final_output);
    Ok(())
}
```

## Live events

`run_streamed` returns before the run ends. The stream gives the events while the workflow runs.

- The events arrive for each turn. There are no token deltas.
- A dropped stream does not stop the run. The runner still tries to write the session, if your process stays alive. It logs a failed write and does not return the error. Cancel the token of the `RunContext` to stop the run. If the server permanently refuses the cancel request, the runner tries again for the limit of one outage, but not for less than 30 s. It then logs a warning, and the run continues.
- A timeout around the `run_streamed` call does not limit the run. Use `RunConfig::timeout`.
- The runner polls the workflow with a query. `TemporalRunnerConfig::with_live_poll_interval` sets the interval (250 ms to 2 s by default).
- `TemporalRunnerConfig::without_live_events` gives the buffered stream. You also get a buffered stream if the worker has an earlier version of this crate.
- While workers of different versions run together, a stream can have a gap or a duplicate if the workers record different events. The session still agrees with the workflow outcome. Use `TemporalRunnerConfig::without_live_events` during the upgrade if you need the buffered stream.

See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Live Events") for the full contract.

## Server outages

A failed wait for the result does not end the run at once. The runner probes the server and waits again.

- The limit of one outage is 5 minutes. It starts at the first error. `TemporalRunnerConfig::with_outage_limit` changes it, and `Duration::ZERO` turns this function off.
- If the runner cannot read how the workflow ended, the error is `RunOutcomeUnknown`. It has the workflow id and the run id. Use `RunOutcomeUnknown::from_run_error` to find it.
- **Do not start a new run before you examine the workflow.** The workflow can still run, and a new run can run the tools two times.
- The session then holds only the user message. The runner does not cancel the workflow.
- A cancel and `RunConfig::timeout` do not make the wait shorter.
- An outer timeout that drops the future of `run`, or of a buffered `run_streamed`, loses the workflow id, the run id and the session write.
- A silent server gives the first error late, and the limit starts only then. If the network drops all packets, `ConnectionOptions::connect_timeout` limits the additional time for the connect.
- The role of the runner needs the permission for `GetWorkflowExecutionHistory` and for `DescribeWorkflowExecution`. The server gives the two calls the same access level.

See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Server Outages").

## Large payloads (claim check)

Temporal limits the size of one payload, and each `call_model` input holds the full conversation. The claim check is an opt-in codec that puts a large payload into a blob store and keeps a small reference in the history.

```rust,ignore
use std::sync::Arc;

use paigasus_helikon_runtime_temporal::claim_check::{ClaimCheckCodec, FsBlobStore};
use temporalio_client::{Client, ClientOptions};

let store = Arc::new(FsBlobStore::open("/mnt/helikon/blobs")?);
let codec = ClaimCheckCodec::new(store);
codec.verify_store().await?;
let options = ClientOptions::new("default")
    .data_converter(codec.into_data_converter())
    .build();
let client = Client::new(connection, options)?;
// Give `client` to TemporalRunner::new and to the worker builder, as before.
```

Use a subdirectory inside the mount as the root, not the mount point: a mount point with no mount is usually an empty directory that exists, and the store then writes to the local disk. On unix, each client and each worker must run as the same user, because `FsBlobStore` creates files with the mode `0600` and directories with the mode `0700`.

A fleet that runs now must turn it on in two steps:

1. Deploy each client and each worker with `ClaimCheckCodec::read_only()`, and call `verify_store()` at start.
2. Deploy each client and each worker without `read_only()`.

In step 1, make the codec with `let codec = ClaimCheckCodec::new(store).read_only();`.

A replay of a workflow runs the codec again for the whole history, with one store call for each offloaded payload, inside one workflow task. Use a fast store close to the workers, and keep runs short enough to replay within the workflow task timeout (10 s by default).

The codec never deletes a blob, so set a lifetime rule on the store that keeps a blob longer than the Temporal retention plus the longest run. A run has no time limit by default, so set `RunConfig::timeout` and use that value in the rule. A workflow reset makes a new run that uses the blobs of the first run again at their first age, so add the age at which you reset a run.

See the [`claim_check` module docs](https://docs.rs/paigasus-helikon-runtime-temporal/latest/paigasus_helikon_runtime_temporal/claim_check/index.html) for the rollback steps, the failure behavior and the limits.

## Live validation

With a local Temporal dev server running:

```bash
TEMPORAL_TEST_SERVER=localhost:7233 cargo test -p paigasus-helikon-runtime-temporal \
  --test temporal_live -- --test-threads=1
```

Tests validate crash-resume (stopping mid-tool-call and resuming), live event delivery, cancellation with partial transcripts, session persistence, and model error handling.

Set `HELIKON_REQUIRE_TEMPORAL=1` to turn the suite's loud skip into a hard
failure. Without a server the tests *pass* (a skipped test is a passing test, and
`cargo test` captures its output), so this is what stops an unattended run from
reporting green while asserting nothing:

```bash
HELIKON_REQUIRE_TEMPORAL=1 TEMPORAL_TEST_SERVER=127.0.0.1:7233 \
  cargo test -p paigasus-helikon-runtime-temporal --test temporal_live -- --test-threads=1
```

CI runs exactly this in the `temporal-it` job
(`.github/workflows/integration.yml`), currently as a signal-only, non-required
check.

## Core concepts

### v0 Constraint Set

The Temporal runtime v0 explicitly does **not** support:

- Hooks and guardrails (arbitrary async code cannot be made deterministic inside a workflow)
- Handoffs (agent-to-agent transfers)
- Nested agents (agent-as-tool is opaque to Temporal)

Hooks, handoffs, and guardrails are rejected at registration time with a descriptive `RegistrationError`. Nested agent-as-tool runs are permitted — registration succeeds — but the nested run executes non-durably inside its tool activity (a crash-retry re-executes the whole nested run). See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "v0 Constraint Set") for details.

### Worker-Side Posture

Your agent's `RunContext` (tenant data, auth claims, permission rules) does **not** cross to the worker — the worker fabricates its own context from its configuration. This is intentional: **the worker's permission and redaction settings are authoritative for tool execution**, and Temporal's durable history is a security boundary. Configure that posture via `WorkerPosture` on the worker builder (`.posture(...)` — `WorkerPosture::default()` follows the defaults of `RunContext`, which include the destructive guards and the privilege guard), and optionally hand the worker request-scoped caller data — tenant id, user id, auth subject — via a client-attached, serializable `Ctx` seed:

```rust,ignore
use paigasus_helikon_core::PermissionMode;
use paigasus_helikon_runtime_temporal::worker::{TemporalAgentWorker, WorkerPosture};
use paigasus_helikon_runtime_temporal::runner::TemporalRunnerConfig;
use serde_json::json;

// Worker side: tighten the posture and reconstitute `Ctx` from the client's seed.
// Prefer `try_with_seeded_ctx` over `with_seeded_ctx` whenever the seed drives
// authorization, so a malformed/hostile seed fails the run instead of silently
// defaulting to the wrong identity.
let worker = TemporalAgentWorker::builder::<MyCtx>()
    .task_queue("helikon-agents")
    .client(client)
    .posture(WorkerPosture::default().with_permission_mode(PermissionMode::Plan))
    .try_with_seeded_ctx(|seed| MyCtx::from_seed(seed))
    .register(agent)?
    .build()?;

// Client side: attach a small, secret-free seed — it's recorded in Temporal history.
let config = TemporalRunnerConfig::new("helikon-agents")
    .with_ctx_seed(json!({ "tenant": "acme" }));
```

Heartbeats (`.heartbeat_interval(duration)`) are opt-in on the worker builder — they speed up crash reclamation on `call_model`/`invoke_tool`, at the cost of also tripping on a live worker whose executor is starved by a blocking tool call. See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Worker-Side Posture and Security Boundary", § "Heartbeats").

### Retry Semantics

- **Model errors**: Non-retryable per [ADR-10](https://smk1085.github.io/paigasus-helikon/contributing/adrs.html). Wrap your model in [`RetryingModel`](https://docs.rs/paigasus-helikon-runtime-tokio/latest/paigasus_helikon_runtime_tokio/struct.RetryingModel.html) if you want model retries.
- **Interrupted model calls**: An operator pause or reset can cancel a model call before its `Finish` event, if `heartbeat_interval` is set. The call then fails with a retryable `ModelCallInterrupted` failure, and Temporal runs it again under `model_retry_policy`. After a pause, the call runs again when the operator unpauses the activity, also with `maximum_attempts: 1`. After a reset, `maximum_attempts: 1` fails the run. If an operator resets attempt 2 or a later attempt, the server discards its result, and the heartbeat timeout ends that attempt.
- **Tool errors**: Returned as outcomes, fed back to the model. They do not fail the activity, except after a cancel.
- **Interrupted tool calls**: An operator pause or reset can cancel a tool call, if `heartbeat_interval` is set. If the tool then returns an error, the call fails with a retryable `ToolCallInterrupted` failure, also for a real tool error. `tool_retry_policy` controls the retry.
  - If the tool returns `Ok` after a cancel, the model gets that result. There is one exception. If an operator resets attempt 2 or a later attempt, the server discards the result, also an `Ok` result. After the heartbeat timeout, the tool runs again, if the policy permits another attempt.
  - A permission denial also goes to the model as usual, and it causes no retry.
  - If the policy permits more than one attempt (the default does), each pause permits one more run of the tool.
- **Crash-retry**: If the activity worker crashes, Temporal retries the activity. A tool can thus run twice, and its side effects can occur twice. Your tools must be idempotent, or you must permit only one attempt.
- **One attempt for tools**: To stop a second run, set `maximum_attempts: 1` in `tool_retry_policy`. This policy applies to all tools of the worker.
  - With one attempt, a crash does not fail the run. A cancelled call that ends with an error also does not fail the run. In these two cases, the model gets a `tool activity failed: …` result, and the run continues.
  - A pause does not cause a second run. There are two exceptions.
    - A tool that panics while its activity is paused can run again.
    - A worker with an older version of this crate can schedule the call. A pause can then run it again.

See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Retry Semantics and Tool Idempotency").

### Payload Budget

Each activity payload includes the full conversation-so-far. Typical budget without the claim check: ~**1.5 MB JSON** per activity, supporting **15–20 turns** with tool outputs **≤50 KB each**. Strategies to fit: bound tool output, limit `max_turns`, monitor in Temporal Web UI. See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Payload Budget and Conversation Size").

### Upgrade Discipline

Replaying workflows against a different version of `paigasus-helikon-core` or this crate can cause non-determinism errors. Activity **input encoding** is not among those hazards — Temporal's replay check compares an activity's id and type only, never its payloads.

Activity inputs are a single self-describing envelope payload, and as of 0.3.0 (SMA-484) that is the **only** shape a worker decodes. **Upgrading from 0.2.0 or 0.2.1 requires a stop at 0.2.2**, which decodes both shapes: land the fleet on 0.2.2, drain in-flight runs, then take 0.3.0. 0.1.x cannot use that bridge — 0.2.2 decodes the 0.2.0/0.2.1 arities specifically, so a 0.1.x fleet must drain or terminate its in-flight runs outright. 0.2.2 ↔ 0.3.0 is compatible both ways for activity inputs and needs no drain for this change. If a 0.3.0 worker does meet a pre-envelope task it logs an error and fails the attempt retryably — re-join a 0.2.2 worker to the task queue and let the runs drain. **That recovery window is not open indefinitely**: a finite `maximum_attempts` on `model_retry_policy` / `tool_retry_policy`, or a set `WorkflowInput::timeout_ms`, can exhaust the retries first, so act promptly or raise those caps for the duration. Because a queued envelope payload is frozen in history, **drain in-flight runs before rolling back below 0.2.2**. Blue-green task queues remain available. See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Upgrade Discipline and Determinism").

## Links

- [API reference (docs.rs)](https://docs.rs/paigasus-helikon-runtime-temporal)
- [Crate docs: detailed reference](https://docs.rs/paigasus-helikon-runtime-temporal/latest/paigasus_helikon_runtime_temporal/)
- [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [Runtimes](https://smk1085.github.io/paigasus-helikon/concepts/runtimes.html)
- [Temporal documentation](https://docs.temporal.io)
- [Source & issues](https://github.com/SMK1085/paigasus-helikon)

## License

Licensed under either of [Apache-2.0](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-APACHE) or [MIT](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-MIT), at your option.
