# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.7.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.7.1...paigasus-helikon-runtime-agentcore-v0.7.2) - 2027-01-02

### Other

- *(docs)* SMA-1046 show the ag-ui server on the gateway page ([#574](https://github.com/SMK1085/paigasus-helikon/pull/574))

## [0.7.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.7.0...paigasus-helikon-runtime-agentcore-v0.7.1) - 2026-12-31

### Added

- *(core)* SMA-1135 tag live events with their branch ([#570](https://github.com/SMK1085/paigasus-helikon/pull/570))

### Fixed

- *(runtime-agentcore)* SMA-1131 complete partial text and tool args after a cancel ([#567](https://github.com/SMK1085/paigasus-helikon/pull/567))

### Added

- A2A gives each branch of a `ParallelAgent` and each node of a `GraphAgent` its own artifact, for example `agent_response/research`. Before, the texts of all branches were mixed in one artifact.
- AG-UI gives each branch its own messages, tool calls and steps. Each frame of a branch has a `subagentRunId`. Before, the texts of two branches could be mixed in one message.
- The SSE stream of `/invocations` and the `/ws` endpoint of the HTTP protocol give the new event `branch_changed` to the client.

### Fixed

- After a cancel or a timeout, an A2A task has the text of each finished message. Before, the artifact could miss text.
- After a cancel or a timeout, an AG-UI client gets the missing text of each finished message. It also gets the missing arguments of a finished tool call. The upgrade notes give the limits for custom agents.
- The Python A2A SDK now reads the text of a live A2A stream. Before, each frame had `append: true`, and the SDK ignored or refused such a frame for a new artifact.
- With no cancel, AG-UI no longer repeats text when the branches of a parallel agent stream at the same time.
- A2A sends the message of a custom agent that streams nothing, also after other text was streamed. Before, this text was lost.
- The answer of a `GraphAgent` with one sink comes one time in AG-UI. In A2A, it comes one time in `agent_response`, also when the model streams no text. Before, it came two times.
- A live A2A stream (`message/stream` or `tasks/resubscribe`) now ends after the last status frame. Before, a client could lose the last events, after a cancel and also at a normal end of a run.
- An A2A run that panics now ends its task, and a live stream gets the final status frame. A task with no terminal state becomes `failed`. A stored terminal state, for example `canceled` or `completed`, and a stored artifact stay. Before, such a task could stay `working`.
- With two A2A runs on one task id, the end of the older run no longer removes the cancel entry of the newer run.

### Upgrade notes

- A2A: a run with a `ParallelAgent` or a `GraphAgent` has more than one artifact. The first one, `agent_response`, has the answer of the run. For a parallel agent, this is the JSON object of the branch outputs. A client that joins all artifacts gets some text two times. After a cancel or a timeout there can be no answer, so the first artifact is then one of a branch.
- A2A: the `artifactId` and the `name` of the stored artifact are now `agent_response`, as in the live frames. Before, the stored id was a random UUID. An id is unique only in its task. A `TaskStore` that uses it as a key over all tasks must use the task id too.
- A2A: the first frame of an artifact in a run has `append: false`, and the others have `append: true`. A client must then create or replace the artifact. A second run of a task replaces the artifacts with the same id. If it has text, it also removes each stored artifact whose id is not `agent_response` or below it, for example the random id of an earlier release. The other artifacts stay. So after a cut of the second run, `agent_response` can hold the answer of the first run.
- A2A: two parallel agents that run one after the other in a sequence can have an equal branch key. These two branches then share one artifact, which has their texts one after the other. Use unique keys to prevent this.
- A2A: the in-memory store keeps the last 512 events of a task. A slow reader or a `tasks/resubscribe` can miss the frame with `append: false`. The client must then read the task with `tasks/get`.
- AG-UI: items of two branches can be open at the same time. A client must connect a frame to its item by the id, and not by the order. A client that does not know `subagentRunId` shows all messages in one thread.
- AG-UI: for a `GraphAgent` with one sink, the answer comes only in the frames of the sink node, with its `subagentRunId`. The run itself has no message for it. So a client that hides the output of subagents can show no final answer.
- HTTP protocol: a Rust client that parses the events with an earlier version of `paigasus-helikon-core` fails on `branch_changed`. Update the client before the server. On `/ws`, use a new `BranchTracker` for each run.
- HTTP protocol: on `/ws`, each marker is one frame and uses the frame budget of the connection. If the deltas of two branches alternate, there can be up to two times as many frames, and the limit then slows the run. AG-UI sends no frame for a marker.
- After `tasks/cancel`, a live A2A stream stays open until the run ends, for at most 10 seconds. This applies only to a run in the same container. `tasks/cancel` answers immediately, as before.
- In AG-UI, a message id or a tool call id can start again after its end. The new content appends to the old content. A client must not treat the second `TEXT_MESSAGE_START` or `TOOL_CALL_START` as a new item.
- The markers make the branch keys and the node names visible to the clients, also in the A2A artifact ids.
- A custom agent that merges a `ParallelAgent` or a `GraphAgent` with other agents must add its own path element to the markers (see the rustdoc of `AgentEvent::BranchChanged`). Without that, text can repeat or go to the wrong branch.
- A custom agent that merges streams and sends no markers has one path. The server matches its text by the content, so it can repeat or omit some words. This is more frequent after a cancel or a timeout.
- A custom agent can change the text that it streamed. The client then gets the full message after the deltas, also in a normal run. White space at the two ends does not count as a change. Text that is only added at the end comes alone. If the agent sends no `ModelUsage`, and the message starts with the first delta, other changed text stays missing, as before. To prevent a repeat, stream the text of the final message.
- A custom agent can forward a `ModelUsage` and a message that is equal to an earlier one. That text now comes again.
- Two custom agents in one path can send equal texts with no `ModelUsage`, one directly after the other. The second text does not go out. Before, AG-UI gave both.

## [0.7.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.16...paigasus-helikon-runtime-agentcore-v0.7.0) - 2026-12-29

### Added

- *(facade)* SMA-1055 name the framework and its version with markers ([#558](https://github.com/SMK1085/paigasus-helikon/pull/558))
- *(runtime-agentcore)* SMA-1067 add interrupts and resume for tool approvals ([#556](https://github.com/SMK1085/paigasus-helikon/pull/556))
- *(runtime-agentcore)* [**breaking**] SMA-1066 speak AG-UI 1.0 and serve it outside AgentCore ([#554](https://github.com/SMK1085/paigasus-helikon/pull/554))

### Fixed

- *(runtime-agentcore)* [**breaking**] SMA-1068 wrap each a2a stream frame in a json-rpc response ([#551](https://github.com/SMK1085/paigasus-helikon/pull/551))

### Changed

- **Breaking:** the AG-UI server speaks AG-UI 1.0. `AgentCoreServer::agui_route` serves it outside AgentCore, on a path of choice and with an `AuthLayer`.

### Fixed

- **Breaking:** each SSE frame of the A2A methods `message/stream` and `tasks/resubscribe` is now a JSON-RPC 2.0 response, as A2A 0.3 requires. Before, a frame was the bare event.

### Upgrade notes

- A client that reads the bare event must now read the `result` member of each frame. The `id` member is the id of the request that opened the stream. A client that uses an A2A SDK needs no change. The stored event log and the non-stream answers do not change.
- `REASONING_*` events replace the `THINKING_*` events. A client that reads `THINKING_*` must read `REASONING_*`.
- `/invocations` in the AG-UI mode answers a refused request with HTTP `400` or `422`, a JSON body `{"error": "..."}` and no event stream. Before, it sent a `RUN_ERROR` event. `/ws` continues to send `RUN_ERROR`.
- A value in `resume` is refused. Before, the server ignored it. A value in `tools`, `state` or `forwardedProps` is still ignored, now with a warning in the log.
- A request with no message that the agent can answer is refused. So is a tool result with no call before it, and a repeated tool call id.
- The alias of a repeated tool call id is `{id}-{n}`. Before, it was `{id}~{n}`, and Anthropic refuses `~` in an id.
- `RUN_ERROR` of a failed run has a fixed text. The cause is in the log.
- A run that the host stops has the outcome `cancelled` in `RUN_FINISHED`. A run whose stream has no terminal event ends with `RUN_ERROR`.

## [0.6.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.15...paigasus-helikon-runtime-agentcore-v0.6.16) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.6.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.14...paigasus-helikon-runtime-agentcore-v0.6.15) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.6.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.13...paigasus-helikon-runtime-agentcore-v0.6.14) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.6.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.12...paigasus-helikon-runtime-agentcore-v0.6.13) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.6.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.11...paigasus-helikon-runtime-agentcore-v0.6.12) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))

### Upgrade notes

- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.6.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.10...paigasus-helikon-runtime-agentcore-v0.6.11) - 2026-12-19

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-runtime-axum

## [0.6.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.9...paigasus-helikon-runtime-agentcore-v0.6.10) - 2026-12-18

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.6.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.8...paigasus-helikon-runtime-agentcore-v0.6.9) - 2026-12-16

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.6.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.7...paigasus-helikon-runtime-agentcore-v0.6.8) - 2026-12-14

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.6.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.6...paigasus-helikon-runtime-agentcore-v0.6.7) - 2026-12-13

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-providers-anthropic, paigasus-helikon-mcp, paigasus-helikon-runtime-axum

## [0.6.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.5...paigasus-helikon-runtime-agentcore-v0.6.6) - 2026-12-08

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.6.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.4...paigasus-helikon-runtime-agentcore-v0.6.5) - 2026-12-07

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.6.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.3...paigasus-helikon-runtime-agentcore-v0.6.4) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.6.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.2...paigasus-helikon-runtime-agentcore-v0.6.3) - 2026-12-06

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-providers-anthropic, paigasus-helikon-mcp, paigasus-helikon-runtime-axum

## [0.6.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.1...paigasus-helikon-runtime-agentcore-v0.6.2) - 2026-12-05

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.6.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.6.0...paigasus-helikon-runtime-agentcore-v0.6.1) - 2026-12-04

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.6.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.5.4...paigasus-helikon-runtime-agentcore-v0.6.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Requires paigasus-helikon-core 0.9. No change to this crate's API.

## [0.5.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.5.3...paigasus-helikon-runtime-agentcore-v0.5.4) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.5.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.5.2...paigasus-helikon-runtime-agentcore-v0.5.3) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.5.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.5.1...paigasus-helikon-runtime-agentcore-v0.5.2) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.5.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.5.0...paigasus-helikon-runtime-agentcore-v0.5.1) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-providers-anthropic, paigasus-helikon-mcp, paigasus-helikon-runtime-axum

## [0.5.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.4.6...paigasus-helikon-runtime-agentcore-v0.5.0) - 2026-11-27

### Other

- *(release)* SMA-868 move to `paigasus-helikon-providers-anthropic` 0.4
- [**breaking**] The `example-anthropic` feature now uses `paigasus-helikon-providers-anthropic` 0.4, a breaking version. The API of this crate does not change.

### Upgrade notes

- If you enable `example-anthropic`, read the `paigasus-helikon-providers-anthropic` 0.4.0 upgrade notes.

## [0.4.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.4.5...paigasus-helikon-runtime-agentcore-v0.4.6) - 2026-11-26

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.4.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.4.4...paigasus-helikon-runtime-agentcore-v0.4.5) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-runtime-axum

## [0.4.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.4.3...paigasus-helikon-runtime-agentcore-v0.4.4) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.4.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.4.2...paigasus-helikon-runtime-agentcore-v0.4.3) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.4.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.4.1...paigasus-helikon-runtime-agentcore-v0.4.2) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.4.0...paigasus-helikon-runtime-agentcore-v0.4.1) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.3.0...paigasus-helikon-runtime-agentcore-v0.4.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Fixed

- *(providers)* SMA-827 round trip gemini thought signatures through a provider data part ([#373](https://github.com/SMK1085/paigasus-helikon/pull/373))

### Upgrade notes

- Requires `paigasus-helikon-core` 0.8 (`ToolDef` is now `#[non_exhaustive]`; see the core CHANGELOG).

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.17...paigasus-helikon-runtime-agentcore-v0.3.0) - 2026-11-21

### Breaking changes

- This version replaces `0.2.16` and `0.2.17`. These versions require `paigasus-helikon-core` 0.7, but they were released as patches, so `cargo update` gave them to users who stay on core 0.6. Both versions are yanked. The content of this version is the same as `0.2.17`.
- This version requires `paigasus-helikon-core` 0.7. If you stay on core 0.6, use `0.2.15`, the last version for core 0.6. A requirement cannot select a version below its minimum, so if your requirement is higher than `0.2.15` (for example a requirement that `cargo add` wrote for a yanked version), change it to `"0.2.15"` first, then run `cargo update`.
- If you already use core 0.7, change your requirement on `paigasus-helikon-runtime-agentcore` to `"0.3"`. If you do not, and your requirement allows the core 0.6 versions (for example `"0.2"`), `cargo update` moves you back to the core 0.6 build after the yank, and your build has two copies of core.

## [0.2.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.16...paigasus-helikon-runtime-agentcore-v0.2.17) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.2.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.15...paigasus-helikon-runtime-agentcore-v0.2.16) - 2026-11-20

### Fixed

- *(core)* SMA-810 give each handoff transfer call a tool result ([#358](https://github.com/SMK1085/paigasus-helikon/pull/358))

## [0.2.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.14...paigasus-helikon-runtime-agentcore-v0.2.15) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.2.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.13...paigasus-helikon-runtime-agentcore-v0.2.14) - 2026-11-20

### Added

- *(core)* SMA-804 add a turn-boundary checkpoint to runcontext ([#346](https://github.com/SMK1085/paigasus-helikon/pull/346))
- *(core)* SMA-803 add deferred tool calls ([#344](https://github.com/SMK1085/paigasus-helikon/pull/344))

## [0.2.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.12...paigasus-helikon-runtime-agentcore-v0.2.13) - 2026-11-12

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.2.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.11...paigasus-helikon-runtime-agentcore-v0.2.12) - 2026-10-01

### Other

- *(deps)* replace yanked yoke-derive, fix a rust 1.99 rustdoc lint ([#284](https://github.com/SMK1085/paigasus-helikon/pull/284))

## [0.2.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.10...paigasus-helikon-runtime-agentcore-v0.2.11) - 2026-09-17

### Other

- updated the following local packages: paigasus-helikon-mcp

## [0.2.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.9...paigasus-helikon-runtime-agentcore-v0.2.10) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.2.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.8...paigasus-helikon-runtime-agentcore-v0.2.9) - 2026-08-23

### Other

- updated the following local packages: paigasus-helikon-runtime-axum

## [0.2.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.7...paigasus-helikon-runtime-agentcore-v0.2.8) - 2026-08-22

### Added

- *(core)* SMA-568 adopt paigasus:: tracing targets in core and the runtimes ([#216](https://github.com/SMK1085/paigasus-helikon/pull/216))

## [0.2.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.6...paigasus-helikon-runtime-agentcore-v0.2.7) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-runtime-tokio, paigasus-helikon-runtime-axum

## [0.2.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.5...paigasus-helikon-runtime-agentcore-v0.2.6) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.2.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.4...paigasus-helikon-runtime-agentcore-v0.2.5) - 2026-08-17

### Other

- updated the following local packages: paigasus-helikon-providers-anthropic

## [0.2.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.3...paigasus-helikon-runtime-agentcore-v0.2.4) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.2.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.2...paigasus-helikon-runtime-agentcore-v0.2.3) - 2026-08-14

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-runtime-axum, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic

## [0.2.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.1...paigasus-helikon-runtime-agentcore-v0.2.2) - 2026-08-13

### Added

- *(runtime-agentcore)* SMA-461 add a2a and ag-ui protocol modes ([#186](https://github.com/SMK1085/paigasus-helikon/pull/186))

## [0.2.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.2.0...paigasus-helikon-runtime-agentcore-v0.2.1) - 2026-08-07

### Other

- *(workflows)* SMA-457 add temporal-it and agentcore-image integration jobs ([#181](https://github.com/SMK1085/paigasus-helikon/pull/181))

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.1.6...paigasus-helikon-runtime-agentcore-v0.2.0) - 2026-08-07

### Added

- *(runtime)* [**breaking**] SMA-482 harden 5xx redaction, session-principal binding, and run caps ([#177](https://github.com/SMK1085/paigasus-helikon/pull/177))

## [0.1.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.1.5...paigasus-helikon-runtime-agentcore-v0.1.6) - 2026-08-04

### Other

- updated the following local packages: paigasus-helikon-runtime-axum

## [0.1.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.1.4...paigasus-helikon-runtime-agentcore-v0.1.5) - 2026-08-04

### Other

- *(deps)* bump rmcp to 3.1 ([#170](https://github.com/SMK1085/paigasus-helikon/pull/170))

## [0.1.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.1.3...paigasus-helikon-runtime-agentcore-v0.1.4) - 2026-07-18

### Fixed

- *(runtime-agentcore)* SMA-456 finalize one-shot json runs on client disconnect ([#150](https://github.com/SMK1085/paigasus-helikon/pull/150))

## [0.1.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.1.2...paigasus-helikon-runtime-agentcore-v0.1.3) - 2026-07-13

### Other

- updated the following local packages: paigasus-helikon-runtime-axum

## [0.1.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.1.1...paigasus-helikon-runtime-agentcore-v0.1.2) - 2026-07-12

### Other

- update Cargo.toml dependencies

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-agentcore-v0.1.0...paigasus-helikon-runtime-agentcore-v0.1.1) - 2026-07-07

### Other

- updated the following local packages: paigasus-helikon-core, paigasus-helikon-runtime-tokio, paigasus-helikon-mcp, paigasus-helikon-providers-anthropic, paigasus-helikon-runtime-axum

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-runtime-agentcore-v0.1.0) - 2026-07-06

### Added

- *(runtime-agentcore)* SMA-332 initial real implementation: AWS Bedrock AgentCore HTTP runtime
  - `AgentCoreServer<Ctx>` — an axum app implementing the AgentCore contract: `GET /ping` health check, `POST /invocations` for agent runs
  - `/invocations` supports both a buffered JSON response and an SSE streaming mode, selected per-request
  - Session handling matched to AgentCore's platform-injected session id/header conventions
  - Runs finalize and cancel cleanly on client disconnect for SSE mode
  - Optional `mcp` feature (on by default): exposes the configured agent as an MCP server over rmcp's stateless streamable-HTTP transport (`paigasus-helikon-mcp`'s `streamable_http_service_with`), for AgentCore's MCP-protocol mode
  - `examples/agent_http.rs` (behind `example-anthropic`) and `examples/mcp_server.rs` (behind `mcp`)
  - `docker/` — an arm64 Dockerfile building a deployable AgentCore container image, plus `scripts/agentcore-image-check.sh` gating image size and cold-start latency for both the plain-HTTP and MCP images

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-runtime-agentcore-v0.0.0) - 2026-05-17

### Added

- *(runtime)* SMA-304 add tokio, axum, temporal, agentcore runtime stubs

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
