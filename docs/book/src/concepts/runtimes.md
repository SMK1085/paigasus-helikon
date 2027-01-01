# Runtimes

`paigasus-helikon-core`'s `Runner` trait is the seam between the agent-loop state machine (`core::transition`, driven inline by `LlmAgent::run`) and *where a run actually executes*. These crates implement or host that seam today, each trading off differently on durability, deployment shape, and operational complexity:

| Crate | Feature | What it is | When to use it |
| --- | --- | --- | --- |
| [`paigasus-helikon-runtime-tokio`](../reference/crates.md) | `runtime-tokio` | Default ephemeral in-process runner | A single process, no crash-resume needs, no network exposure required |
| [`paigasus-helikon-runtime-axum`](../reference/crates.md) | `runtime-axum` | Self-hosted HTTP/SSE/WebSocket agent server | You need a network-accessible agent server with replayable runs, and you own the deployment |
| [`paigasus-helikon-runtime-actix`](../reference/crates.md) | `runtime-actix` | Self-hosted actix-web HTTP/SSE/WebSocket agent server, API-identical to `runtime-axum` | You're embedding into an existing actix-web service |
| `paigasus-helikon-runtime-temporal` | `runtime-temporal` | Durable runner backed by the [Temporal](https://temporal.io) Rust SDK | A run must survive a worker crash or restart — long-running, multi-tool-call agents where losing progress is expensive |
| `paigasus-helikon-runtime-agentcore` | `runtime-agentcore` | AWS Bedrock AgentCore container shim | You want a managed, serverless-ish deployment target on AWS and are fine with AgentCore's container/microVM contract |

The `runtime-tokio`, `runtime-axum` and `runtime-actix` crates are covered in their own chapters — see [Axum Server Runtime](./axum-server.md) for the self-hosted HTTP/SSE/WebSocket server and its actix-web variant (`paigasus-helikon-runtime-actix`). This page covers `paigasus-helikon-runtime-temporal` and `paigasus-helikon-runtime-agentcore`, both first shipped in the same release (SMA-332); the AgentCore section below also covers its A2A and AG-UI protocol modes, added in SMA-461.

## `paigasus-helikon-runtime-temporal` — durable runner

`TemporalRunner` implements `Runner`, but instead of driving `core::transition` in-process, it starts a Temporal *workflow* and awaits its result. Each model turn and each tool call becomes a Temporal *activity*; Temporal's event-history replay reconstructs the loop's position after a worker crash, so **a run that crashes mid-tool-call resumes from the last completed activity** rather than re-executing the whole run.

### Architecture in one paragraph

The client-side `TemporalRunner::run()` starts an internal agent-loop workflow on a configured task queue and awaits its outcome. The workflow is a thin, deterministic adapter over a pure `DurableDriver` (SDK-free, unit-testable) that drives `core::transition` exactly like the ephemeral loop does, but requests a `call_model` activity per model turn and one `invoke_tool` activity per tool call (started concurrently, bounded by `parallel_tool_call_limit`) instead of calling `Model::invoke`/`Tool::invoke` directly. A `TemporalAgentWorker` process registers the agent's tools/model/settings and serves those activities.

### Live events

`run_streamed` returns before the run ends, and the stream gives the events while the workflow runs. The events arrive for each turn: there are no token deltas. The tool results of one turn arrive together.

A dropped stream does not stop the run. The runner still tries to write the session, if your process stays alive. It logs a failed write and does not return the error. To stop the run, cancel the token of the `RunContext`. If the server permanently refuses the cancel request, the runner tries again for the limit of one outage, but not for less than 30 s. It then logs a warning, and the run continues. To limit its time, set `RunConfig::timeout`, because a timeout around the `run_streamed` call does not limit the run.

The runner polls the workflow with a query, and a worker must answer each poll. `TemporalRunnerConfig::with_live_poll_interval` sets the interval. `TemporalRunnerConfig::without_live_events` gives the buffered stream, which arrives after the run. A worker with an earlier version of the crate also gives a buffered stream. While workers of different versions run together, a stream can have a gap or a duplicate if the workers record different events. The session still agrees with the workflow outcome. Use `without_live_events` during the upgrade if you need the buffered stream. See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Live Events").

### Server outages

A failed wait for the result does not end the run at once. The runner probes the server and waits again. The limit of one outage is 5 minutes, and it starts at the first error. `TemporalRunnerConfig::with_outage_limit` changes it, and `Duration::ZERO` turns this function off.

If the runner cannot read how the workflow ended, the error is `RunOutcomeUnknown`. It has the workflow id and the run id, and `RunOutcomeUnknown::from_run_error` finds it. **Do not start a new run before you examine the workflow.** The workflow can still run, and a new run can run the tools two times. The session then holds only the user message, and the runner does not cancel the workflow.

A cancel and `RunConfig::timeout` do not make the wait shorter. An outer timeout that drops the future of `run`, or of a buffered `run_streamed`, loses the workflow id, the run id and the session write.

A silent server gives the first error late, and the limit starts only then. If the network drops all packets, `ConnectionOptions::connect_timeout` limits the additional time for the connect.

The role of the runner needs the permission for `GetWorkflowExecutionHistory` and for `DescribeWorkflowExecution`. The server gives the two calls the same access level. A role with no permission to read the workflow history gets its error at the limit, not at once. See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Server Outages").

### v0 constraint set (rejected at registration, fail-fast)

- **Hooks and guardrails** — arbitrary user async code cannot be made deterministic inside a workflow.
- **Handoffs** — agent-to-agent transfers are not supported by the durable driver.
- **Nested agent-as-tool runs** — permitted, but execute *non-durably* inside their tool activity: a crash-retry re-executes the whole nested run.

### Worker-side security posture

The caller's `RunContext` (tenant data, auth claims, permission rules) does **not** cross the client→worker boundary — it isn't serializable in general. The worker fabricates its own tool-side context from its configuration, and *that* configuration — not the caller's — is authoritative for permission enforcement and output redaction on every tool call the worker executes. Treat Temporal's durable history as a persistence boundary: redaction applies before a tool result is recorded, exactly as it does in the ephemeral loop.

That worker-side posture is **configurable**, not fixed: a `WorkerPosture` value set via `TemporalAgentWorkerBuilder::posture(...)` groups the permission mode, deny/allow/guard rules, a permission policy, an approval handler, the built-in destructive guards, output redaction, and extra secrets into one builder call (`WorkerPosture::default()` follows the defaults of `RunContext`, and these now include the privilege guard, so an unconfigured worker asks before `sudo` and denies it without an approval handler). A client can also attach a small, explicit, serializable seed (`TemporalRunnerConfig::with_ctx_seed`) that the worker's seeded `Ctx` factory reconstitutes per run — request-scoped caller data, never posture — enabling a worker-registered permission policy to make per-tenant authorization decisions without ever serializing the policy itself (when the posture mode reaches the policy — `Bypass` and `DontAsk` short-circuit it). See the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Worker-Side Posture and Security Boundary") for the full contract, including the fail-fast-on-bad-seed guarantee.

### Retry, heartbeats, and payload notes

Model errors are non-retryable at the Temporal layer (per ADR-10 — wrap the model in `runtime-tokio`'s `RetryingModel` for retries). Tool errors are returned as data and do not fail the activity, except after a cancel. After a crash mid-tool-call, Temporal retries the call. A tool can thus run twice, and its side effects can occur twice, so tools must be idempotent or have only one attempt.

Opt-in heartbeats (`TemporalAgentWorkerBuilder::heartbeat_interval`) speed up reclaiming a *crashed* worker's in-flight `call_model`/`invoke_tool` attempt, but can also trip on a *live* worker whose executor is starved by a blocking tool call — offload blocking work via `tokio::task::spawn_blocking`.

With heartbeats on, an operator pause or reset can cancel a model call before its `Finish` event. The call then fails with a retryable `ModelCallInterrupted` failure, and Temporal runs it again under `model_retry_policy`. After a pause, it runs again when the operator unpauses the activity, also with `maximum_attempts: 1`. After a reset, `maximum_attempts: 1` fails the run. If an operator resets attempt 2 or a later attempt, the server discards its result, and the heartbeat timeout ends that attempt.

With heartbeats on, a pause or a reset can also cancel a tool call. If the tool then returns an error, the call fails with a retryable `ToolCallInterrupted` failure, also for a real tool error. `tool_retry_policy` controls the retry. If the tool returns `Ok` after a cancel, the model gets that result. There is one exception. If an operator resets attempt 2 or a later attempt, the server discards the result, also an `Ok` result. After the heartbeat timeout, the tool runs again, if the policy permits another attempt. A permission denial also goes to the model as usual, and it causes no retry. If the policy permits more than one attempt (the default does), each pause permits one more run of the tool.

To stop a second run, set `maximum_attempts: 1` in `tool_retry_policy`. This policy applies to all tools of the worker. With one attempt, a crash does not fail the run. A cancelled call that ends with an error also does not fail the run. In these two cases, the model gets a `tool activity failed: …` result, and the run continues.

A pause then does not cause a second run. There are two exceptions. A tool that panics while its activity is paused can run again. A worker with an older version of this crate can schedule the call, and a pause can then run it again.

Each activity payload carries the full conversation-so-far (plus the `Ctx` seed, if set, on every `render_instructions`/`invoke_tool` call), so without the claim check, plan for roughly 1.5 MB of JSON as the practical v0 budget (~15–20 turns with tool outputs ≤ 50 KB each). Those payloads are a single self-describing envelope per activity, so future additions to an activity's *own* input fields stay backward- and forward-compatible — a change inside a nested `paigasus-helikon-core` type such as `ModelRequest` still breaks the wire. Upgrading a worker fleet also wants care: see the [crate docs](https://docs.rs/paigasus-helikon-runtime-temporal) (§ "Upgrade Discipline and Determinism") for the one-release-at-a-time and drain-before-rollback rules.

The claim check removes the limit of one payload. It is opt-in: give a `claim_check::ClaimCheckCodec` with a `BlobStore` (`FsBlobStore`; `MemoryBlobStore` is for tests and one process) to each client and each worker. A large payload then goes to the store, and the history holds a small reference. It does not decrease the number of bytes. Turn it on in two deploy steps: first with `read_only()` and a `verify_store()` call at start, then without `read_only()`. See the [module docs](https://docs.rs/paigasus-helikon-runtime-temporal/latest/paigasus_helikon_runtime_temporal/claim_check/index.html) for the rollback steps and the blob lifetime rule.

See the [crate README](https://docs.rs/paigasus-helikon-runtime-temporal) and its crate-level docs for the full contract, worked examples, and live-validation instructions (`temporal server start-dev` + an env-gated integration suite covering crash-resume).

## `paigasus-helikon-runtime-agentcore` — managed AWS deployment

`AgentCoreServer` doesn't implement `Runner` itself — like `runtime-axum`, it's a *hosting shim*: an axum app that wraps a `Runner` (`TokioRunner` by default) behind the exact HTTP contract AWS Bedrock AgentCore's Runtime expects, so the same agent can be deployed as a managed AgentCore container without hand-rolling the platform's endpoints.

AgentCore recognizes four container protocols; this crate implements all four. A container is configured for exactly one `serverProtocol`, so a deployment calls exactly one `serve_*` method:

| Protocol | Bind | Endpoint(s) | Contract highlight |
| --- | --- | --- | --- |
| HTTP (default) | `0.0.0.0:8080` | `POST /invocations` (JSON or SSE), `GET /ping`, optional `GET /ws` (feature `ws`) | `/ping` returns exactly `{"status":"Healthy"}` / `{"status":"HealthyBusy"}`; session pinning via `X-Amzn-Bedrock-AgentCore-Runtime-Session-Id` (33–256 chars) |
| MCP (feature `mcp`, default on) | `0.0.0.0:8000` | `POST /mcp` (stateless streamable-HTTP) | Platform-injected `Mcp-Session-Id` must be accepted without ever having been issued by this server |
| A2A (feature `a2a`, default on) | `0.0.0.0:9000` | `POST /` (JSON-RPC 2.0), `GET /.well-known/agent-card.json`, `GET /ping` | Errors are **A2A-specification** codes on an HTTP `200`; AWS's `-32051`…`-32055` table is platform-side and never emitted from the container |
| AG-UI (feature `ag-ui`, default on) | `0.0.0.0:8080` | `POST /invocations` (SSE), `GET /ws`, `GET /ping` | Shares HTTP mode's port *and* path — merge one router or the other into an app, never both |

**A2A stream frames.** Each SSE `data` field of `message/stream` and `tasks/resubscribe` is a JSON-RPC 2.0 response: `id` is the id of the request that opened the stream, and `result` is the event.

**Parallel branches.** The HTTP protocol gives the `branch_changed` markers of a `ParallelAgent` or a `GraphAgent` to the client (see [Events of parallel branches](agent-loop.md#events-of-parallel-branches)). On `/ws`, each run needs a new `BranchTracker`. The A2A and AG-UI modes separate the branches for the client:

- **A2A** gives each branch its own artifact. The artifact `agent_response` has the answer of the run, and `agent_response/research` has the text of the branch `research`. For a `ParallelAgent`, the answer is the JSON object of the branch outputs. The first frame of an artifact in a run has `append: false`. After a cancel or a timeout there can be no answer.
- **AG-UI** gives each branch its own messages, tool calls and steps, and each frame of a branch has a `subagentRunId`. Items of two branches can be open at the same time. In one branch, one text or one tool call is open at a time. So the interleaved tool calls of one agent come one after the other.

**Partial deltas over A2A and AG-UI.** After a cancel or a timeout, `ParallelAgent` and `GraphAgent` stop their live deltas, but they still give each finished message. Both modes send the missing text, and AG-UI also sends the missing tool arguments. A live A2A stream (`message/stream` or `tasks/resubscribe`) ends after the last status frame. It can wait at most 10 seconds for this, only for a run in the same container. In AG-UI, a message id or a tool call id can start again after its end, and the new content appends. A custom agent that merges streams and sends no `BranchChanged` markers has one path, so some of its words can repeat or be absent. A custom agent can change its text after it streamed. The client can then get the full message after the deltas, also in a normal run.

**A2A tasks and durability.** A2A adds a task lifecycle (`submitted → working → completed/failed/canceled`) addressable by `tasks/get` and re-attachable by `tasks/resubscribe`. Those only mean something across container lifetimes if tasks outlive one, and the default `InMemoryTaskStore` does not — implement the `TaskStore` trait over a database and install it with `AgentCoreServerBuilder::task_store` when clients rely on resubscription. Note also that a **client disconnect does not cancel an A2A task**, deliberately inverting `/invocations`' behaviour: resubscription exists to survive a dropped stream, so only `tasks/cancel` produces `canceled`.

**AG-UI 1.0, also outside AgentCore.** The AG-UI mode speaks [AG-UI 1.0](https://docs.ag-ui.com/spec/1.0/). `AgentCoreServer::agui_route("/ag-ui")` serves the same runs on a path of your choice: it takes an `AuthLayer`, ignores the AgentCore session header, and adds `GET /healthz` outside the authentication. Only one router in an app can have `GET /healthz`, so call `.without_health_route()` on each other one. A refused request gets HTTP `400` or `422` and no event stream. `context` and tool rounds in the history reach the model. The agent cannot use `tools`, `state` and `forwardedProps`: the server ignores a value there with a warning in the log. It refuses a value in `resume` when interrupts are off. The server never runs a tool call from the history of a client.

**Tool approvals over AG-UI.** `AgentCoreServerBuilder::agui_interrupts` turns on the interrupts of AG-UI for `/invocations` and `agui_route`. A tool call that needs an approval then ends the run with the outcome `interrupt`. A new run with `resume` approves or denies the call. The tool and its arguments come from the server, and an approval runs the tool at most one time. Without the setting, and on `/ws`, such a call is denied. **An approval by a person needs a durable `InterruptStore`**: the in-memory store loses the open interrupts at a restart, and the answer then gets an error. If the `AuthLayer` sets a `Principal`, only that principal can approve. With no `Principal`, for example with one shared bearer value, each caller that knows the interrupt id can approve. A resumed run finishes its answered calls also when the client disconnects. The README of the crate has the wire format and the error codes.

**AG-UI is stateless per request.** AG-UI clients resend the whole conversation each turn while the runner seeds the model with `history ++ input.messages`, so pairing a persisted session with a full client history would double-count every prior turn. Each request therefore gets a fresh, unshared session — AG-UI mode cannot use a persistent session backend in v0, the same limitation MCP mode carries.

**WebSocket frame quotas.** Both WebSocket endpoints pace and split outbound frames to stay inside AgentCore's documented 64 KB/frame and 250 frames/second limits, budgeting against the conservative reading of each. Splitting keeps a frame a valid protocol event wherever it can — a long text delta becomes several smaller deltas — falling back to `helikon.chunk` envelopes only for events that cannot be split into several valid events. On `/ws` of the HTTP protocol, each `branch_changed` event is one frame. If the deltas of two branches alternate, there can be up to two times as many frames, and the limit then slows the run. AG-UI sends no frame for a marker.

Containers are **linux/arm64 mandatory**, ship from a private ECR repository, and are capped at 2 GB / 2 vCPU / 8 GB. This crate's `docker/Dockerfile` builds a `scratch`/musl image; measured on the ticket's validation run, the dependency-free `echo_http` example built to 1.31 MB and the model-backed `agent_http` example (real provider client, rustls/aws-lc-rs, statically linked) to 3.27 MB — both comfortably under the 30 MB size gate — with app-exec-to-`/ping`-ready cold starts of 9–11 ms, well under the 50 ms acceptance-criteria gate (CI re-measures on a shared arm64 runner against a deliberately looser 250 ms budget — a difference of measuring instrument, not a relaxed criterion). (AWS's own microVM provisioning, documented at roughly 2–5 seconds, happens platform-side before the container's entrypoint ever runs, and is outside what this measurement — or this crate — can influence.) See [`docs/runbooks/agentcore-image-check.md`](https://github.com/SMK1085/paigasus-helikon/blob/main/docs/runbooks/agentcore-image-check.md) for the full measurement procedure.

AWS publishes a stable CDK L2 construct for deployment: `aws-cdk-lib/aws-bedrockagentcore`'s `Runtime` construct takes an `AgentRuntimeArtifact.fromEcrRepository(...)` and exposes `.addEndpoint(...)`; the same `Runtime` accepts `protocolConfiguration: ProtocolType.MCP`, `ProtocolType.A2A`, or `ProtocolType.AG_UI` to switch it out of the default HTTP mode. The full snippet lives in the [crate README](https://docs.rs/paigasus-helikon-runtime-agentcore).

**Client disconnects (HTTP and AG-UI modes)**: both `/invocations` transports — buffered JSON and SSE — drive the run on a detached task and hold a `CancellationToken` drop-guard, so a client that walks away mid-run cancels the run *and* still gets its turn finalized into the `Session`. The session keeps the complete items of the run. A cut model turn is not stored as a complete assistant message. This is the deliberate trade: a disconnected client should not keep burning model tokens. Note that agentcore has no per-session serialization lock (unlike [`runtime-axum`](./axum-server.md)), so a cancelled run's finalize can overlap a retry of the same session id — AgentCore pins a session to a container, which makes genuinely concurrent same-session invocations unlikely enough in practice that the lock isn't worth its cost here.

**Termination is abrupt** — AgentCore documents no `SIGTERM` contract. In HTTP mode, durable conversation state belongs in a `Session` backend (SQLite/Postgres/Redis), never in container memory. In MCP and AG-UI modes this doesn't apply the same way: each call gets a fresh, unshared in-memory session by construction, so neither can use a persistent session backend in v0 at all — a known v0 limitation, not a deployment mistake to fix via configuration. The exception is an open tool approval of AG-UI: it belongs in a durable `InterruptStore`. In A2A mode it applies twice over: conversation state belongs in a `Session` backend *and* tasks belong in a durable `TaskStore`, or both vanish with the microVM.

## Deferred tool calls

Only `TokioRunner` supports deferred tool calls. It validates a resume request, records the deferral in the session and runs the approved calls. See [Deferred tool calls](./permissions-guardrails-hooks.md#deferred-tool-calls).

`runtime-agentcore` uses it for AG-UI when `agui_interrupts` is set (see above).

`TemporalRunner`, `runtime-axum`, `runtime-actix` and the other modes of `runtime-agentcore` do not support deferral. Each of them clears the deferral flag on the run context and logs a warning. A `Defer` in these runtimes is a deny. `TemporalRunner` also rejects a resume: a run with resolutions, or a session with an open deferral, returns `RunError::InvalidResume` with the reason `ResumeUnsupported`.

## Framework markers

Helikon puts a few markers on the wire, so that a tool can see which framework an
agent uses. These markers are **hints for tools, not proof**. Any server or client can
send the same values, and an app can turn them off. Do not use a marker for a
permission, a limit or a routing decision.

| Where | Marker |
| --- | --- |
| Model calls of the OpenAI, Anthropic, Gemini and LiteLLM providers | `User-Agent: paigasus-helikon/<version>` |
| AG-UI server (`runtime-agentcore`) | `GET /.well-known/paigasus-helikon.json` gives `{"framework":"helikon","version":"<version>"}` |
| `GET /openapi.json` of the Axum and actix servers | `info.x-paigasus-helikon-version` and the title `Paigasus Helikon Agent Server` |
| A2A agent card | `capabilities.extensions` with the URI `https://paigasus.io/extensions/helikon/v1` |
| OpenTelemetry (feature `otel`) | `paigasus_helikon::otel::tracer` gives the scope `paigasus-helikon` |

`<version>` is the version of `paigasus-helikon-core`, not of the facade crate. The
OpenTelemetry scope is the exception: it has the version of the facade crate. No marker holds an agent name, a host name or data of the
app. No answer has a marker header.

One switch turns all of them off. Call it before you build models, servers and routers.
A model reads it when you build the model, and the marker route when you build the
router. The OpenAPI field and the A2A card read it at each request.

```rust,ignore
paigasus_helikon::core::markers::disable();
```

A provider adds the `User-Agent` only to the HTTP client that it builds. A client that
you pass with `http_client` keeps its own value. To add your token before the Helikon
token, build the client with `markers::user_agent()`. The Bedrock provider adds no
marker, because the AWS SDK controls its `User-Agent`. An HTTP proxy also gets the
`User-Agent`, on the `CONNECT` request. A custom A2A card has the entry
only after `agent_card_helikon_extension()`.

`serve_agui` serves the marker document by default. `agui_router` and `agui_route` do
not, because an app can merge them and axum panics on two routes with one path. Use
`marker_route(true)` for them. The marker document is outside the authentication of
`AgUiRoute`. An authentication
layer that you put around the whole app also covers it.

## Choosing between them

- Need a network endpoint you host and operate yourself, with no crash-resume requirement? **`runtime-axum`** — or **`runtime-actix`** if you're embedding into an existing actix-web service; the two are API-identical apart from a handful of unavoidable framework deltas (see [Axum Server Runtime](./axum-server.md#actix-web-variant)).
- Need a run to survive a worker crash or a long-running multi-hour agent to keep progress across restarts? **`runtime-temporal`.**
- Deploying onto AWS Bedrock AgentCore's managed Runtime platform specifically? **`runtime-agentcore`** — note its HTTP mode still delegates to `TokioRunner` under the hood (no crash-resume of its own; pair with `runtime-temporal`'s `Runner` if both properties are needed simultaneously, though that combination is untested as of this writing).
- Everything else (tests, single-shot scripts, embedding in your own async runtime)? **`runtime-tokio`**, the default.
