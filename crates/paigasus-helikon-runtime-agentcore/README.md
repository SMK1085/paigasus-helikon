# paigasus-helikon-runtime-agentcore

AWS Bedrock AgentCore runtime shim for the [Paigasus Helikon](https://github.com/SMK1085/paigasus-helikon) AI SDK — a Rust SDK for building AI agents. `AgentCoreServer` wraps a `paigasus-helikon-core` [`Agent`](https://docs.rs/paigasus-helikon-core/latest/paigasus_helikon_core/trait.Agent.html) in an [axum](https://crates.io/crates/axum) app that satisfies AWS Bedrock AgentCore's Runtime container contract — its default **HTTP protocol** (port 8080, with an optional WebSocket), its **MCP protocol** (port 8000), its **A2A protocol** (port 9000), or its **AG-UI protocol** (port 8080) — so the same agent can be deployed as a managed AgentCore Runtime without hand-rolling the contract's endpoints. It delegates execution to [`paigasus-helikon-runtime-tokio`](https://crates.io/crates/paigasus-helikon-runtime-tokio)'s `TokioRunner` by default and reuses `paigasus-helikon-runtime-axum`'s `SessionProvider`/`ContextProvider` traits, so a self-hosted deployment and an AgentCore deployment of the same agent share one provider vocabulary.

## Install

```bash
cargo add paigasus-helikon-runtime-agentcore
```

Most users enable the `runtime-agentcore` feature on the [`paigasus-helikon`](https://crates.io/crates/paigasus-helikon) facade instead, which re-exports this crate as `paigasus_helikon::runtime_agentcore`:

```bash
cargo add paigasus-helikon --features runtime-agentcore
```

## Quick start

The crate ships a dependency-free `echo_http` example — no model provider, no TLS stack — as the fastest way to see the HTTP-protocol contract end to end:

```bash
cargo run -p paigasus-helikon-runtime-agentcore --example echo_http

curl -s localhost:8080/ping
curl -s -X POST localhost:8080/invocations \
    -H 'content-type: application/json' -H 'accept: application/json' \
    -d '{"prompt":"hi there"}'
```

Building your own server looks like:

```rust,ignore
use std::sync::Arc;

use paigasus_helikon_runtime_agentcore::AgentCoreServer;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = AgentCoreServer::<()>::builder()
        .with_default_context() // Ctx = () satisfies Default
        .agent(Arc::new(my_agent))
        .build()?;

    server.serve().await?; // binds 0.0.0.0:8080, blocks until terminated
    Ok(())
}
```

A model-backed variant (behind the `example-anthropic` feature, used as the size/cold-start acceptance-criteria image) ships as `examples/agent_http.rs`.

## HTTP-protocol mode (`AgentCoreServer::serve`)

Binds `0.0.0.0:8080` — AgentCore's fixed HTTP-protocol port — and never returns until the process is terminated.

### `GET /ping`

A dedicated, always-responsive health-check handler backed by its own shared state — it never touches the runner, the agent, the session provider, or any in-flight invocation, so a stuck or slow invocation can never delay or starve a health check.

| Status | JSON body | When |
| --- | --- | --- |
| `200 OK` | `{"status":"Healthy"}` | Steady state (default) |
| `200 OK` | `{"status":"HealthyBusy"}` | After `PingState::set_busy(true)` (exposed via `AgentCoreServer::ping_state()` for tools flagging long-running async work) |

Both variants add `time_of_last_update` (Unix seconds) once a genuine status *transition* has occurred — never on the initial steady state, and never re-stamped by a repeated call reporting the same status. The exact casing (`Healthy` / `HealthyBusy`) is part of AgentCore's contract and is not configurable.

### `POST /invocations`

Request body — exactly one of three JSON shapes:

| Shape | Example | Semantics |
| --- | --- | --- |
| `messages` | `{"messages": [...]}` | Explicit `Item` list — multi-turn context or non-text content parts |
| `prompt` | `{"prompt": "hi there"}` | Shorthand for a single user text message |
| `input` | `{"input": "hi there"}` | Identical semantics to `prompt`; AgentCore's own SDK examples use both spellings |

Response — selected by the request's `Accept` header:

| `Accept` | Status | Body |
| --- | --- | --- |
| `application/json` | `200 OK` | Buffered `{"final_output": "...", "usage": {...}}`, returned once the run reaches a terminal event |
| default / `text/event-stream` | `200 OK` | Server-Sent Events — one `data: <AgentEvent JSON>` frame per event, terminated by the run's `RunCompleted`/`RunFailed` event |

**Parallel branches.** A `branch_changed` event names the branch of a `ParallelAgent` or the node of a `GraphAgent` that sends the events after it: `{"type":"branch_changed","path":["research"]}`. `BranchTracker` of `paigasus-helikon-core` gives the path of each event. Use a new tracker for each run. A client must ignore an event type that it does not know.

Session resolution — an optional request header pins the invocation to a session:

| Header | Validation | Absent |
| --- | --- | --- |
| `X-Amzn-Bedrock-AgentCore-Runtime-Session-Id` | 33–256 characters (rejected with `400` otherwise) | Fresh, unshared session (one microVM instance is, by AgentCore's execution model, already one session) |

### `GET /ws` (feature `ws`, default on)

An optional endpoint of the HTTP-protocol contract, carrying the same request vocabulary as `POST /invocations` over a persistent connection.

| | |
| --- | --- |
| Inbound | One **text** frame per request, each a JSON `InvocationRequest` (the same three body shapes) |
| Outbound | One JSON text frame per `AgentEvent`, terminated by `run_completed`/`run_failed` |
| Binary frames | Unsupported — the connection closes with code `1003` |
| Malformed JSON | A `run_failed` frame; the connection stays open |
| Concurrency | One run at a time. A request arriving mid-run cancels the in-flight run and **waits for it to finish** before starting the next, so the interrupted turn's session write lands first |
| Session | Read once from the upgrade request's headers, validated exactly as `/invocations` does |
| Parallel branches | The `branch_changed` events of `/invocations`. A cancelled run can end at the path of a branch, so each run needs a new `BranchTracker` |

## A2A-protocol mode (feature `a2a`, default on; `AgentCoreServer::serve_a2a`)

AgentCore's **A2A runtime type**: JSON-RPC 2.0 on port 9000 with agent-card discovery.

| | |
| --- | --- |
| Bind address | `0.0.0.0:9000` (fixed, distinct from HTTP/AG-UI's 8080 and MCP's 8000) |
| Endpoints | `POST /` (JSON-RPC 2.0), `GET /.well-known/agent-card.json`, `GET /ping` |

| Method | Transport | Behaviour |
| --- | --- | --- |
| `message/send` | JSON | Runs to completion; returns the finished `Task` with its artifacts |
| `message/stream` | SSE | Same run, streamed as `status-update` / `artifact-update` events (see the frame shape below) |
| `tasks/get` | JSON | Store lookup |
| `tasks/cancel` | JSON | Cancels a live run — see the taxonomy below |
| `tasks/resubscribe` | SSE | Replays a task's event log, then live-tails it to the terminal |
| `tasks/pushNotificationConfig/*` | JSON error | `-32003` PushNotificationNotSupported |
| authenticated extended card | JSON error | `-32004` UnsupportedOperation |
| anything else | JSON error | `-32601` MethodNotFound |

Each SSE `data` field of `message/stream` and `tasks/resubscribe` is a JSON-RPC 2.0 response, as A2A 0.3 requires. `id` is the id of the request that opened the stream, and `result` is the event:

```json
{"jsonrpc":"2.0","id":"req-1","result":{"kind":"status-update","taskId":"…","contextId":"…","status":{"state":"working","timestamp":"…"},"final":false}}
```

The task store keeps the bare events, so a custom `TaskStore` needs no change.

**One artifact for each branch.** Each branch of a `ParallelAgent` and each node of a `GraphAgent` has its own artifact, so the texts of two branches that run at the same time never mix. A run without these agents has one artifact.

| Artifact id and name | Text |
| --- | --- |
| `agent_response` | The text of the run itself, with its answer. For a `ParallelAgent`, this is the JSON object of the branch outputs. For a `GraphAgent` with one sink, it is the text of the sink |
| `agent_response/research` | The text of the branch `research` |
| `agent_response/research/web` | The text of the branch `web` of a parallel agent in the branch `research` |

- The ids are stable for loops, for a second run of the task and for a replay. In a branch key, `%` becomes `%25` and `/` becomes `%2F`. A client can see the branch keys and the node names.
- Two parallel agents that run one after the other in a sequence can have an equal branch key. These two branches then share one artifact, which has their texts one after the other. Use unique keys to prevent this.
- The first frame of an artifact in a run has `append: false`: it creates the artifact, or it replaces the one with the same id. The others have `append: true`. If the task store refuses a frame, the next frame of the artifact has `append: false` and the full text.
- The task has `agent_response` first, and then the branches in the order of their first text. So a client that reads only the first artifact gets the answer. A client that joins all artifacts gets some text two times.
- A second run of a task replaces the artifacts with the same id and keeps the others. If the task store cannot read the task at the end of a run with text, the artifacts of the earlier runs are lost. If the second run has text, it also removes each stored artifact whose id is not `agent_response` or below it, for example the random id of an earlier release. After a cut of the second run, `agent_response` can hold the answer of the first run. Two live runs on one task replace the artifacts of each other, and a frame of one run can add its text to the artifact of the other.
- The in-memory store keeps the last 512 events of a task. A `tasks/resubscribe` or a slow reader can thus miss the `append: false` frame of an artifact. Read the task with `tasks/get` in this case.

**Text after a cancel or a timeout.** `ParallelAgent` and `GraphAgent` then stop their live deltas, but they still give each finished message. The server sends one `artifact-update` frame for each message with missing text. So the artifact of each branch has the text of each finished message. The run has no answer after a cut, so the task can have no `agent_response`.

A live stream (`message/stream` or `tasks/resubscribe`) ends after the last status frame. To do this, it can wait at most 10 seconds for a run in the same container.

**Custom agents.** A custom agent that merges streams and sends no `BranchChanged` markers has one path, so it has one artifact. The server then matches text by its content, and it can repeat or omit some words. A custom agent can also change its text after it streamed. The client can then get the full message after the deltas, also in a normal run. One case is different: if the agent sends no `ModelUsage`, and the message starts with the first delta, the changed part stays missing.

**Error codes are A2A-specification codes carried on an HTTP `200`, never AWS's platform table.** AWS documents `-32051`…`-32055` for conditions its *platform* reports to a client in front of the container (throttling, runtime unavailable). Those are never emitted from inside it. What this crate emits is the specification's taxonomy — `-32001` TaskNotFound, `-32002` TaskNotCancelable, `-32005` ContentTypeNotSupported, plus the JSON-RPC core codes.

Inbound `taskId` / `contextId` on `message/send` and `message/stream`:

| Inbound | Behaviour |
| --- | --- |
| `taskId` absent | Mint a new task (the common case) |
| `taskId` names a known, non-terminal task | Continue it |
| `taskId` names a known, terminal task | `-32602` — a terminal task cannot take more input |
| `taskId` names an unknown task | `-32001` |
| `contextId` present, session header absent | Use it as the context |
| `contextId` disagrees with the session header | **Header wins** — platform-authoritative beats client-supplied |

Request parts are text-only; a `file` or `data` part answers `-32005` rather than being silently dropped.

`tasks/cancel` answers `-32001` for an unknown task, `-32002` for one already terminal, `-32002` for one with no live run in this container, and `-32002` when the run reaches its own terminal first — in that last case the stored state is left exactly as the run wrote it, never overwritten with `canceled`.

**A client disconnect does not cancel an A2A task.** This is deliberately the opposite of `/invocations`' behaviour: `tasks/resubscribe` exists precisely so a dropped stream can be reattached, and cancelling on disconnect would mean a resubscribing client could only ever find cancelled tasks. Only `tasks/cancel` produces `canceled`.

**Tasks live in memory by default and are lost when the container stops.** `AgentCoreServerBuilder::task_store` takes any `TaskStore` implementation — back it with a database for deployments whose clients rely on `tasks/get`/`tasks/resubscribe` across container lifetimes.

The agent card is derived from the configured agent (name, description, one matching skill), reports *this crate's* version — a library cannot read its host binary's — and **omits `url`** unless `AGENTCORE_RUNTIME_URL` or `AgentCoreServerBuilder::agent_card_url` supplies one, since `0.0.0.0` is a bind address rather than somewhere a client can connect. `AgentCoreServerBuilder::agent_card` replaces the derived card wholesale.

```bash
cargo run -p paigasus-helikon-runtime-agentcore --example a2a_server --features a2a
```

## AG-UI-protocol mode (feature `ag-ui`, default on; `AgentCoreServer::serve_agui`)

AgentCore's **AG-UI runtime type**: [AG-UI 1.0](https://docs.ag-ui.com/spec/1.0/) over SSE and WebSocket. To serve AG-UI outside AgentCore, see [below](#ag-ui-outside-agentcore-agentcoreserveragui_route).

| | |
| --- | --- |
| Bind address | `0.0.0.0:8080` — the same port as the HTTP protocol, per AWS's contract |
| Endpoints | `POST /invocations` (SSE), `GET /ws`, `GET /ping` |
| Request body | AG-UI's `RunAgentInput`, see [the table](#ag-ui-request-fields) |
| Response | AG-UI events: `RUN_STARTED` (with `protocolVersion` `1.0`), `TEXT_MESSAGE_*`, `REASONING_*`, `TOOL_CALL_*`, `STEP_*`, `CUSTOM`, `RUN_FINISHED`/`RUN_ERROR` |
| Refused request | HTTP `400` or `422` with `{"error": "..."}` and no event stream. An error about an interrupt also has a `code`, and can have the status `409` or `500`. On `/ws`, a `RUN_ERROR` frame |

AG-UI and the HTTP protocol are alternative `serverProtocol` settings for one container and share both port and path, so a deployment runs one or the other — and `agui_router()`/`router()` must never both be merged into one app.

`/invocations` here is **SSE only**: it does not honour `Accept: application/json`, because the AG-UI contract defines no buffered form.

**AG-UI mode is stateless per request and cannot use a persistent session backend in v0.** AG-UI clients resend the whole conversation each request while the runner seeds the model with `history ++ input.messages`, so pairing a persisted session with a full client history would double-count every prior turn. Each request therefore gets a fresh, unshared session, and `messages` is treated as the entire conversation. The AgentCore session header is still validated. If it is present, it replaces the `threadId` of the body.

**Concurrent agents.** Each branch of a `ParallelAgent` and each node of a `GraphAgent` has its own messages, tool calls and steps. Each frame of a branch has a `subagentRunId`, which is new for each invocation of the branch. The frames of the run itself have no such field.

- Items of two branches can be open at the same time, as AG-UI 1.0 permits. A client must connect a frame to its item by `messageId` or `toolCallId`, and not by the order of the frames.
- In one branch, one text or one tool call is open at a time. So interleaved tool calls of one agent come one after the other.
- The server sends no `SUBAGENT_STARTED`. The `CUSTOM` frame `helikon.agent_updated` with the same `subagentRunId` gives the name of the agent.
- A client that does not know `subagentRunId` shows all messages in one thread.
- For a `GraphAgent` with one sink, the answer comes only in the frames of the sink node, with its `subagentRunId`. The run itself has no message for it. So a client that hides the output of subagents can show no final answer.

**A cancel or a timeout.** `ParallelAgent` and `GraphAgent` then stop their live deltas, but they still give each finished message and tool call. The server sends the missing text and the missing tool arguments. So a `messageId` or a `toolCallId` can start again after its end, and the new content appends. A client must not treat the second start as a new item.

A custom agent that merges streams and sends no `BranchChanged` markers has one path, and its frames have no tag for its streams. For such an agent, and for an agent that changes its streamed text, the limits of the A2A mode apply (see "Custom agents" there).

### AG-UI request fields

The server drops no field in silence. A warning in the log has the names of the keys or tools, and never a value.

| Field | Result |
| --- | --- |
| `threadId`, `runId` | Necessary on `agui_route`. On `/invocations` and `/ws`, the server makes a missing one |
| `messages` | Necessary, with at least one message that the agent can answer. With a [`resume`](#tool-approvals-agentcoreserverbuilderagui_interrupts), the list can be empty |
| `parentRunId` | Comes back in `RUN_STARTED` |
| `context` | Reaches the model as a user message, after the leading system messages |
| `protocolVersion` | The server always answers with its own version. A version that is not 1.x gives a warning in the log |
| `tools` | Ignored with a warning in the log. The model does not see the tools of the client, so it never calls them |
| `state` | Ignored with a warning in the log. The server sends no state events, so the state of the client does not change |
| `forwardedProps` | Ignored with a warning in the log. CopilotKit always sends a value here |
| `resume` | Answers the [open interrupts](#tool-approvals-agentcoreserverbuilderagui_interrupts) of the thread. `422` on `/ws` and when interrupts are off |
| Unknown fields | Ignored with a warning in the log, as AG-UI 1.0 demands |

- `content` can be a text or a list of parts. `text`, `image` and `audio` parts reach the model. The server skips other parts with a warning in the log.
- Tool calls and tool results in the history reach the model. The server never runs a call from the history. A call with no result gets a result text that says so. If a call has two results, the first one counts. A result with no call and a repeated call id give `422`.
- `reasoning` and `activity` messages do not reach the model.
- **The model sees the history as true.** The server is stateless, so it cannot check it. A client can write an answer or a tool result that never existed. Do not make a security decision from the history. Let the tools check the permissions of the caller.
- A run that the host stops ends with `RUN_FINISHED` and the outcome `cancelled`.
- A failed run ends with `RUN_ERROR` and a fixed text. The cause is in the log, target `paigasus::runtime_agentcore::agui`.

### Tool approvals (`AgentCoreServerBuilder::agui_interrupts`)

With this setting, a tool call that needs an approval ends the run with an AG-UI interrupt. A new run with `resume` continues it. Without the setting, and always on `/ws`, such a call is denied.

```rust,ignore
let server = AgentCoreServer::<()>::builder()
    .agent(Arc::new(my_agent))
    .context_provider(Arc::new(my_context_with_a_permission_policy))
    .agui_interrupts(AgUiInterrupts::new(Arc::new(my_database_store)))
    .build()?;
```

A call needs an approval when the permission policy gives `AskUser` or `Defer`, or when a guard rule asks. The guards that are on by default are included. If the context has an `ApprovalHandler`, that handler decides, and only its `Defer` gives an interrupt. A run inside an `AgentAsTool` or a workflow cannot give an interrupt: a call there that would have to wait is denied.

The run ends with this event:

```json
{
  "type": "RUN_FINISHED", "threadId": "thread-1", "runId": "run-1",
  "outcome": {"type": "interrupt", "interrupts": [{
    "id": "3f0c…", "reason": "tool_call", "message": "Approve call to pay?", "toolCallId": "call_1",
    "responseSchema": {"type": "object", "properties": {"approved": {"type": "boolean"}}, "required": ["approved"]},
    "expiresAt": "2026-12-29T12:00:00Z",
    "metadata": {"tool_name": "pay", "tool_input": {"amount": 5}, "ag-ui:tool-execution": "server"}
  }]}
}
```

The answer is a run with the same `threadId`, a new `runId`, and one entry for **each** open interrupt:

```json
{
  "threadId": "thread-1", "runId": "run-2", "messages": [],
  "resume": [{"interruptId": "3f0c…", "status": "resolved", "payload": {"approved": true}}]
}
```

`{"approved": false}` and the status `cancelled` deny the call. The form is that of the AG-UI adapter for Strands.

- The tool, the arguments and the conversation come from the server. The client cannot change them. The server checks only the form of `messages`, and ignores `context` with a warning in the log. A new user message in the same request gives `422`, because it would disappear: send it after the resumed run.
- An approval runs the tool at most one time, also when two answers come at the same time. If the server stops after it accepted the answer, the tool can also run zero times, or stop in the middle of its work. The server does not start it again. So make the work of such a tool safe to stop, or check its result.
- When the client closes the connection of a resumed run, the server first finishes the answered calls. Then it stops the run. The approval is used up, so a stop would lose it or cut the tool in the middle. A tool that never ends needs a run timeout.
- A refused answer runs nothing, and the interrupt stays open.
- If output redaction changed the shown arguments or the message, `metadata` has `"helikon:redacted": true`. The tool gets the real arguments. Show this to the person who decides.
- **Redaction does not change `TOOL_CALL_ARGS`.** The stream has the raw arguments, also when `helikon:redacted` is `true`. This is important if a program in front of the agent logs the stream, or if the person who approves must not see the arguments.
- The log gets one line for each decision, with the principal, the interrupt id and the tool, and without the arguments.

| `code` | Status | Cause |
| --- | --- | --- |
| `PENDING_INTERRUPTS` | `409` | The thread has open interrupts, and the request has no `resume` and no `Principal` |
| `UNKNOWN_INTERRUPT_ID` | `409` | The thread has no such interrupt: a wrong id, a wrong thread or caller, or a lost store |
| `INTERRUPT_ALREADY_ANSWERED` | `409` | The interrupt has an answer. The outcome is not known: do not assume that the tool ran, or that it did not run |
| `INTERRUPT_NOT_OPEN` | `409` | The interrupt was open when the request came, but then a different answer was faster or the store lost it. The outcome is not known |
| `INTERRUPT_EXPIRED` | `409` | An approval after `expiresAt` |
| `PARTIAL_RESUME` | `422` | An open interrupt has no answer |
| `INVALID_PAYLOAD` | `422` | The payload is not exactly `{"approved": true}` or `{"approved": false}` |
| `INTERRUPT_RESUME_ERROR` | `422`, `500` | Two answers for one interrupt, or an error of the store |

A run that cannot store its interrupt ends with `RUN_ERROR` and one of these codes.

**After a lost connection.** A client can lose the answer to its request:

- It lost `RUN_FINISHED` and does not know the interrupts. If the request has a `Principal`, a run with no `resume` gives the same open interrupts again and calls no model. With no `Principal`, it gives `PENDING_INTERRUPTS`, because the interrupt id is then the only secret. That client must use a new thread, or wait until the keep time ends.
- It lost the result of its `resume`. The same answer again gives `INTERRUPT_ALREADY_ANSWERED`, or `INTERRUPT_NOT_OPEN` if the two requests come at the same time. If the store could not keep the record of the answer, it gives `UNKNOWN_INTERRUPT_ID`. To go on, send each interrupt with the status `cancelled`, together with the whole conversation. If the thread has no open interrupt and **all** entries are `cancelled`, the server ignores them with a warning in the log and starts a normal run.

AG-UI 1.0 recommends that a server ignores each entry that it does not know. This server does that only for `cancelled`. An approval of an unknown interrupt gives an error, because the client believes that the tool runs.

**Keep time.** An interrupt can be approved for 24 hours. `AgUiInterrupts::keep_time` changes that. Until then, the thread accepts only answers. After it, a denial still works, and a request with no `resume` drops the interrupt and starts a normal run.

**An approval by a person needs a durable store.** `AgUiInterrupts::in_memory` is for tests and development: a restart loses the open interrupts, and replicas do not share them. For production, implement `InterruptStore` over a database. It must compare keys byte for byte, and its `claim` must be atomic for all replicas and compare the id. Otherwise a different caller can approve a call, or a tool can run two times. Call `assert_interrupt_store` in a test of your store. The store holds the raw conversation and the raw tool arguments, so protect it as you protect a session store.

**Limits.** One stored run can have 4 MiB as JSON text (`AgUiInterrupts::max_run_bytes`). A larger run ends with `RUN_ERROR`, and the tool calls that wait for an approval do not run. Tools that needed no approval can have run before, so a new run can repeat their effects. The in-memory store keeps 1024 runs and 64 MiB. One principal can have 256 runs, and at that limit it loses its own oldest run. When the store is full, the caller that uses the most loses its oldest run. If that is the caller of the new run and it has no other run, the new run ends with `RUN_ERROR`.

**Who can approve.** Each client that can call the route can approve the calls of its own threads. Use interrupts only if that is correct for your tools.

- If the `AuthLayer` sets a `Principal`, an interrupt belongs to that principal and its thread.
- With no `Principal`, nobody owns a thread. Each caller that knows the thread id and the interrupt id can approve the call. The server logs one warning about this.
- A bearer value that many people share is one caller. `BearerAuth` checks only such a value, so it sets no `Principal`, and the limit for each principal has no effect. The program in front of the agent must then control who approves.
- **Do not set one common `Principal` for many people.** The server gives the open interrupts, with their ids, to each request with that principal and the thread id. So a second person needs only the thread id to approve. Set a different `Principal` for each person, or set none.
- With no `Principal`, also with `BearerAuth`, one client can fill the in-memory store and so remove the open interrupts of all others. Their tools do not run, and their answers get `UNKNOWN_INTERRUPT_ID`. Limit the requests of each client in the program in front of the agent.

The event `CUSTOM` with the name `helikon.approval` still comes before the interrupt, for clients that read it. New clients use the interrupt.

### AG-UI outside AgentCore (`AgentCoreServer::agui_route`)

`agui_route` gives an axum `Router` with AG-UI on a path of your choice. The AgentCore session header has no effect on it.

```rust,ignore
let server = AgentCoreServer::<()>::builder()
    .agent(Arc::new(my_agent))
    .with_default_context()
    .build()?;

let auth = BearerAuth::from_file("/run/secrets/agent-bearer")?;
let app = Router::new()
    .merge(server.agui_route("/ag-ui").auth(Arc::new(auth)).router());
```

- `auth` takes an `AuthLayer` of `paigasus-helikon-runtime-axum`. `BearerAuth` of that crate is a ready layer for one bearer value. A refused credential gives `401` with the `WWW-Authenticate` value of the layer. With no layer, all requests are admitted.
- `GET /healthz` gives `200` with no credential. `without_health_route` removes it. Two routers with `/healthz` in one app panic at start, so keep this route on only one of them.
- When the client closes the connection, the server cancels the run. A resumed run first finishes the [answered calls](#tool-approvals-agentcoreserverbuilderagui_interrupts).

The example `agui_server` is such a server, with an offline model and a tool that needs an approval. `examples/agui_client.mjs` runs it with the official AG-UI client:

```bash
AGENT_BEARER="$(openssl rand -hex 32)"; export AGENT_BEARER
cargo run -p paigasus-helikon-runtime-agentcore --example agui_server --features ag-ui
```

## WebSocket frame quotas

Both WebSocket endpoints pace and split outbound frames to stay inside AgentCore's documented limits (64 KB per frame, 250 frames/second), budgeting against the conservative reading of each. Splitting keeps a frame a valid protocol event wherever it can — a long text delta becomes several smaller deltas — and falls back to `helikon.chunk` envelopes only for events whose payload cannot be split into several valid events. A client that never sends oversize payloads never sees an envelope; one that might must reassemble `helikon.chunk` frames in `seq` order until `final` is `true`.

On `/ws` of the HTTP protocol, each `branch_changed` event is one frame and uses this budget. If the deltas of two branches alternate, there can be up to two times as many frames, and the limit then slows the run. AG-UI sends no frame for a marker.

## Feature flags

| Feature | Default | Enables |
| --- | --- | --- |
| `mcp` | ✅ | MCP-protocol mode (`serve_mcp`, port 8000) |
| `a2a` | ✅ | A2A-protocol mode (`serve_a2a`, port 9000) + `TaskStore` |
| `ag-ui` | ✅ | AG-UI-protocol mode (`serve_agui`, port 8080) and `agui_route` |
| `ws` | ✅ | The optional `GET /ws` endpoint on the HTTP protocol |
| `example-anthropic` | | Pulls the Anthropic provider in for `examples/agent_http.rs` only |

A deployment serving one protocol pays for all four by default. Opt out to compile the rest away:

```bash
cargo add paigasus-helikon-runtime-agentcore --no-default-features --features a2a
```

## MCP-protocol mode (feature `mcp`, default on; `AgentCoreServer::serve_mcp`)

AgentCore also supports an **MCP runtime type**: instead of the HTTP-protocol contract above, the container serves the configured agent as a single MCP tool over rmcp's streamable-HTTP transport.

| | |
| --- | --- |
| Bind address | `0.0.0.0:8000` (fixed, distinct from HTTP mode's 8080) |
| Endpoint | `POST /mcp` — streamable-HTTP, **stateless mode** |
| Session header | `Mcp-Session-Id`, platform-injected and never initialized by this server — stateless mode is required so an unrecognized, platform-generated id is accepted rather than rejected |
| Bonus | A trivial `GET /ping` also answers on port 8000 (not part of MCP itself; cheap insurance for probes that expect *something* there) |

`AgentCoreServer::mcp_router()`/`serve_mcp()` configure rmcp with `with_legacy_session_mode(false)` and `disable_allowed_hosts()` — the latter because rmcp's DNS-rebinding guard defaults to accepting only a loopback `Host` header, and real AgentCore traffic arrives from inside the platform's microVM with an arbitrary one; AgentCore's microVM boundary is the actual network perimeter here, not this in-process check.

(rmcp 3 renamed `with_stateful_mode` to `with_legacy_session_mode`. Per SEP-2567 sessions are removed from protocol version `2026-07-28`, so a client negotiating that version is served statelessly regardless of the flag; it still governs the legacy `< 2026-07-28` path, which is where the platform-injected session id would otherwise be rejected.)

```bash
cargo run -p paigasus-helikon-runtime-agentcore --example mcp_server --features mcp
```

## Docker image

`docker/Dockerfile` is a multi-stage build: a `rust:1.95-alpine` (musl) builder stage produces a statically linked `aarch64-unknown-linux-musl` binary, stripped and shipped alone in a `FROM scratch` final image (no libc, no shell, nothing else). Build context must be the workspace root (it's a Cargo workspace).

The builder stage's `RUN` uses a BuildKit cache mount, so BuildKit is required — the default since Docker 23; set `DOCKER_BUILDKIT=1` if it's been disabled in your environment, otherwise the build fails with `dockerfile parse error … Unknown flag: mount`.

```bash
# Minimal-overhead image (no model provider, no TLS stack):
docker build --platform linux/arm64 \
  -f crates/paigasus-helikon-runtime-agentcore/docker/Dockerfile \
  --build-arg EXAMPLE=echo_http \
  -t helikon-agentcore-echo .

# Model-backed image (the size/cold-start acceptance-criteria image):
docker build --platform linux/arm64 \
  -f crates/paigasus-helikon-runtime-agentcore/docker/Dockerfile \
  --build-arg EXAMPLE=agent_http --build-arg FEATURES=example-anthropic \
  -t helikon-agentcore-agent .
```

`linux/arm64` is hardcoded because AgentCore's own runtime targets are arm64 microVMs — AgentCore images are **linux/arm64 mandatory**, private-ECR, ≤ 2 GB.

Measured on Docker Desktop 29.5.3, native arm64 macOS (`scripts/agentcore-image-check.sh`; see the [runbook](https://github.com/SMK1085/paigasus-helikon/blob/main/docs/runbooks/agentcore-image-check.md) for the full procedure):

| Metric | Value | Gate |
| --- | ---: | --- |
| `helikon-agentcore-echo` image size (AC gate) | 1.31 MB | < 30 MB |
| `helikon-agentcore-agent` image size (AC gate) | 3.27 MB | < 30 MB |
| echo `exec`→`/ping`-200 (AC gate) | 11 ms | < 50 ms |
| agent `exec`→`/ping`-200 (AC gate) | 9 ms | < 50 ms |

Both gates passed with wide margin. Neither number includes AWS's own microVM provisioning latency (documented by AWS as roughly 2–5 seconds) — that happens entirely platform-side, before AgentCore ever execs the container's entrypoint, and is outside this crate's control.

## Deploying with AWS CDK

AWS publishes a stable L2 construct library for AgentCore Runtime: `aws-cdk-lib/aws-bedrockagentcore` (`Runtime`, `AgentRuntimeArtifact`, `ProtocolType`). Push the image built above to a private ECR repository, then:

```typescript
import * as ecr from 'aws-cdk-lib/aws-ecr';
import * as agentcore from 'aws-cdk-lib/aws-bedrockagentcore';

const repository = ecr.Repository.fromRepositoryName(this, 'AgentRepo', 'my-agent-repo');
const artifact = agentcore.AgentRuntimeArtifact.fromEcrRepository(repository, 'v1.0.0');

// HTTP-protocol mode (`AgentCoreServer::serve`, port 8080) — the default;
// omit `protocolConfiguration` entirely for this mode.
const runtime = new agentcore.Runtime(this, 'MyAgentRuntime', {
  runtimeName: 'myAgent',
  agentRuntimeArtifact: artifact,
});

runtime.addEndpoint('production', {
  version: '1',
  description: 'Stable production endpoint — pinned to v1',
});

// A non-default protocol instead sets `protocolConfiguration` on the `Runtime`
// props above — everything else (artifact, endpoint) is unchanged:
//   protocolConfiguration: agentcore.ProtocolType.MCP,    // serve_mcp,  port 8000
//   protocolConfiguration: agentcore.ProtocolType.A2A,    // serve_a2a,  port 9000
//   protocolConfiguration: agentcore.ProtocolType.AG_UI,  // serve_agui, port 8080
```

## Abrupt termination and session persistence

AgentCore gives no documented `SIGTERM` contract — termination (idle timeout, max lifetime, or scale-down) can be abrupt. **In HTTP-protocol mode**, durable conversation state belongs in the configured `Session` backend (e.g. `paigasus-helikon-sessions-sqlite`/`-postgres`/`-redis` via a custom `SessionProvider`), never in container memory — the default `InMemorySessionProvider` loses everything on termination, same as any in-process cache. **In A2A-protocol mode**, the same applies twice over: conversation state belongs in the `Session` backend, and A2A *tasks* belong in a durable `TaskStore` (`AgentCoreServerBuilder::task_store`) if clients rely on `tasks/get`/`tasks/resubscribe` surviving a restart — the default `InMemoryTaskStore` loses every task with the microVM. **In AG-UI-protocol mode**, persistence is unavailable in v0: every request gets a fresh, unshared session (see that section above). The exception is an open tool approval: it belongs in a durable `InterruptStore`, because the in-memory one loses it with the microVM. **In MCP-protocol mode**, this guidance likewise does not apply: `AgentCoreServer::mcp_router`/`serve_mcp` always give the wrapped `McpAgentServer` a fresh, unshared in-memory session per call (mirroring `paigasus-helikon-mcp`'s own per-call-context design) and do not consult this server's configured session/context providers at all — MCP mode cannot use a persistent session backend in v0.

## Session keys carry no principal in this runtime

This crate reuses `paigasus-helikon-runtime-axum`'s `SessionProvider` trait, whose
`session` method now takes a `SessionKey<'_>` (principal + caller-supplied id)
instead of a bare `Option<&str>` — see that crate's README for the full
migration story. In *this* runtime a `SessionProvider` always gets a key with the
`principal` `None`: the AgentCore routes have no `AuthLayer` seam, and each session already runs in its own
microVM instance, so the validated session id is the whole identity here. A
custom `SessionProvider` supplied via `AgentCoreServerBuilder::session_provider`
must not expect principal-based separation — including via
`SessionKey::storage_key`, which reduces to a stable per-id key when the
principal is absent. That is the intended behaviour, not an oversight; see the
crate docs (§ "Session keys carry no principal in this runtime") for the full
rationale. This is only about the `SessionProvider`. `agui_route` has an
`AuthLayer`, does not use the `SessionProvider`, and binds tool approvals to the
`Principal` of the request.

## Framework markers

These are hints for tools, not proof. `paigasus_helikon_core::markers::disable()` turns
all of them off. Call it before you build the server.

- `serve_agui` serves `GET /.well-known/paigasus-helikon.json`, outside the
  authentication. It holds the framework name and the version of
  `paigasus-helikon-core`. `agui_router` and `agui_route` do not have it by default,
  because an app can merge them and axum panics on two routes with one path. Call
  `marker_route(true)` on the builder or on the `AgUiRoute`. The router reads the switch
  when you build it.
- The derived A2A card (the switch applies at each request) has the extension `https://paigasus.io/extensions/helikon/v1`. A
  card from `agent_card` has it only after `agent_card_helikon_extension()`.

## Links

- [API reference (docs.rs)](https://docs.rs/paigasus-helikon-runtime-agentcore)
- [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [Runtimes](https://smk1085.github.io/paigasus-helikon/concepts/runtimes.html)
- [Image size/cold-start runbook](https://github.com/SMK1085/paigasus-helikon/blob/main/docs/runbooks/agentcore-image-check.md)
- [AWS Bedrock AgentCore documentation](https://docs.aws.amazon.com/bedrock-agentcore/)
- [Source & issues](https://github.com/SMK1085/paigasus-helikon)

## License

Licensed under either of [Apache-2.0](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-APACHE) or [MIT](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-MIT), at your option.
