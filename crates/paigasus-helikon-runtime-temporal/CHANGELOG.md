# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.9.0...paigasus-helikon-runtime-temporal-v0.9.1) - 2027-01-02

### Added

- *(runtime-temporal)* SMA-460 add a claim-check payload codec ([#576](https://github.com/SMK1085/paigasus-helikon/pull/576))

### Upgrade notes

- The new claim check (`claim_check::ClaimCheckCodec`) is opt-in. Without it, each byte on the wire is the same as before. You give it to the Temporal client of each client process and of each worker, through `DataConverter`.
- A fleet that runs must turn it on in two deploy steps. First, deploy each client and each worker with `ClaimCheckCodec::read_only()`, and call `verify_store()` at start. Then deploy without `read_only()`.
- A process without the codec cannot read a reference. Read the rollout and rollback steps in the `claim_check` module docs before you turn it on.
- The codec never deletes a blob. Set a lifetime rule on the store that keeps a blob longer than the Temporal retention plus the longest run.

## [0.9.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.14...paigasus-helikon-runtime-temporal-v0.9.0) - 2026-12-31

### Added

- *(runtime-temporal)* [**breaking**] SMA-459 deliver live events from run_streamed ([#564](https://github.com/SMK1085/paigasus-helikon/pull/564))

### Fixed

- *(runtime-temporal)* SMA-1125 wait for the result again after a server outage ([#571](https://github.com/SMK1085/paigasus-helikon/pull/571))

### Upgrade notes

- `run_streamed` delivers the semantic events while the run is in progress. `TemporalRunnerConfig::with_live_poll_interval` sets the poll interval.
- **Breaking:** `run_streamed` returns before the run ends and before the session write. Read the stream to its end before you use the result or the session.
- **Breaking:** the run continues after you drop the stream, and it can write the session after the drop. Cancel the token of the `RunContext` to stop the run. Your process must stay alive until the run ends, or the session gets no write. As before, a failed session write is only logged.
- **Breaking:** a `timeout` around the `run_streamed` call no longer limits the run. Use `RunConfig::timeout`.
- By default, each `run_streamed` call now sends queries to the Temporal server during the run. The first query goes after 250 ms. The interval doubles while no new events arrive, up to 2 s. New events set it back to 250 ms, and a full page causes the next query at once. `TemporalRunnerConfig::with_live_poll_interval` with longer intervals reduces the queries. `TemporalRunnerConfig::without_live_events` stops them.
- `TemporalRunnerConfig::without_live_events()` restores the earlier behavior.
- Upgrade the workers to get live events. With a worker of an earlier version, the events arrive at the end of the run. While workers of different versions run together, a stream can have a gap or a duplicate if the workers record different events. The session still agrees with the workflow outcome. Use `TemporalRunnerConfig::without_live_events` during the upgrade if you need the buffered stream.
- A server outage no longer ends a run at once. The runner waits again, with a limit of 5 minutes for each outage. `run` can thus wait more than 5 minutes longer than before. An outer timeout that drops the future of `run`, or of a buffered `run_streamed`, loses the session write and the ids.
- The limit starts at the first error. A silent server gives this error late. If the server still accepts connections and the limit is not zero, the error comes after up to 135 s with the default keep-alive, or after up to 70 s without keep-alive. If the network drops all packets, it can come later, because the runner also waits for the TCP connect timeout of the operating system. Set `ConnectionOptions::connect_timeout` to limit this time.
- In an outage, the runner calls `DescribeWorkflowExecution`. The server gives this call the same access level as `GetWorkflowExecutionHistory`, which the runner already uses. Examine your rules if you have a custom authorizer.
- `TemporalRunnerConfig::with_outage_limit(Duration::ZERO)` restores one wait for the result.
- If the runner cannot read how the workflow ended, the error is now `RunOutcomeUnknown` inside `RunError::Other`, with a new text. Do not start a new run before you examine the workflow. It can still run, and a new run can run the tools two times.
- An HTTP host holds its session lock for the longer wait. The `RunFailed` text that it sends to clients now holds the workflow id and the run id.
- A permanent answer of the server no longer stops the cancel requests at once. They stop when such answers continue for the limit of one outage, but not before 30 s.

## [0.8.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.13...paigasus-helikon-runtime-temporal-v0.8.14) - 2026-12-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.8.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.12...paigasus-helikon-runtime-temporal-v0.8.13) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core

## [0.8.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.11...paigasus-helikon-runtime-temporal-v0.8.12) - 2026-12-26

### Other

- updated the following local packages: paigasus-helikon-core

## [0.8.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.10...paigasus-helikon-runtime-temporal-v0.8.11) - 2026-12-25

### Other

- updated the following local packages: paigasus-helikon-core

## [0.8.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.9...paigasus-helikon-runtime-temporal-v0.8.10) - 2026-12-24

### Fixed

- *(providers-openai)* in-band api_error rule, tolerant 4xx read, provider name, url redaction ([#530](https://github.com/SMK1085/paigasus-helikon/pull/530))

## [0.8.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.8...paigasus-helikon-runtime-temporal-v0.8.9) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))
- *(runtime-temporal)* SMA-1021 retry a tool call that was cancelled and failed ([#525](https://github.com/SMK1085/paigasus-helikon/pull/525))
- *(runtime-temporal)* SMA-1020 retry a model call that was cancelled before its finish event ([#524](https://github.com/SMK1085/paigasus-helikon/pull/524))
- *(core)* SMA-1005 close eight gaps in the command guards ([#522](https://github.com/SMK1085/paigasus-helikon/pull/522))
- *(core)* SMA-967 continue a resumed run after an assistant message ([#506](https://github.com/SMK1085/paigasus-helikon/pull/506))

### Upgrade notes

- A run with no new input now adds a "Continue." user message when the
  history ends with an assistant message or holds only `System` items. The
  runner adds the message to the model request only. The session never stores
  it.
- The message is in `WorkflowInput::conversation`, the workflow start input.
  A run in progress does not change on replay.
- See the upgrade notes of `paigasus-helikon-core` for the effects.
- A worker without an `approval_handler` now denies a Bash call that runs
  `sudo`, `doas`, `su`, `pkexec` or `run0`. To run these programs and to keep
  the destructive guards, set the posture
  `WorkerPosture::default().without_default_guards().with_guard_rules(GuardRule::destructive_defaults())`.
  `with_guard_rules` replaces the list, so put your own guards in the same
  `Vec`.
- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.8.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.7...paigasus-helikon-runtime-temporal-v0.8.8) - 2026-12-19

### Fixed

- *(core)* SMA-956 end the finalizing turn with a user message ([#501](https://github.com/SMK1085/paigasus-helikon/pull/501))

## [0.8.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.6...paigasus-helikon-runtime-temporal-v0.8.7) - 2026-12-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.8.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.5...paigasus-helikon-runtime-temporal-v0.8.6) - 2026-12-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.8.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.4...paigasus-helikon-runtime-temporal-v0.8.5) - 2026-12-13

### Fixed

- *(core)* SMA-909 offer handoffs on the first turn of an agent with an output type and no tools ([#459](https://github.com/SMK1085/paigasus-helikon/pull/459))
- *(core)* SMA-908 fail a run after three turns with only unknown tool calls ([#460](https://github.com/SMK1085/paigasus-helikon/pull/460))

### Upgrade notes

- The new `AgentError::UnknownToolCallsRepeated` fails a run when the model calls only unknown tools on 3 turns in sequence. The limit of 3 is fixed. The `transition()` change is replay-breaking for a Temporal run in progress. It affects a run whose model already made only unknown calls on 3 turns in sequence, and that already scheduled the tool activities of the third turn. On replay, `transition()` now fails the run at that turn, so Temporal reports a non-determinism error. Other runs replay without a change.
- Before the upgrade, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the crate docs.
- The set of registered tool names, MCP tool names included, is part of the replay surface. Drain the in-flight runs, or use a blue-green task queue, before you rename or remove a tool.
- `AgentError::UnknownToolCallsRepeated` arrives on Temporal as `AgentError::Other` with the same text.
- A `DurableDriver` user must append the items of the current turn to the conversation before `transition()`, and must keep the `ToolResult` text of the activities. If not, the count is wrong and the rule does not fire.

## [0.8.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.3...paigasus-helikon-runtime-temporal-v0.8.4) - 2026-12-08

### Fixed

- *(core)* SMA-903 fail a no-tools run on a tool call and skip checks for unknown tools ([#458](https://github.com/SMK1085/paigasus-helikon/pull/458))

### Upgrade notes

- The `transition()` change is replay-breaking for a Temporal run in progress. It affects a run whose agent has no tools and that already scheduled a tool activity for an unknown call. On replay, `transition()` now fails the run at that turn, so Temporal reports a non-determinism error.
- Before the upgrade, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the crate docs.
- A `DurableDriver` user must give `AgentPlan::tool_defs` the same tools that the worker executes. When `tool_defs` is empty, a model turn with a tool call fails the run.
- The new `AgentError::ToolCallsWithoutTools` arrives on Temporal as `AgentError::Other` with the same text.
- The change to `execute_tool_call` is not replay-breaking. Temporal records the activity result, and a replay does not run the activity again. A new activity for an unknown tool now gives the result `unknown tool: <name>`. Before, it gave `permission denied: ...`. The activity already dropped the `PermissionDenied` event, so only the result text changes.

## [0.8.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.2...paigasus-helikon-runtime-temporal-v0.8.3) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.8.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.1...paigasus-helikon-runtime-temporal-v0.8.2) - 2026-12-06

### Fixed

- *(core)* SMA-871 fail the run when the model calls a tool under tool_choice none ([#439](https://github.com/SMK1085/paigasus-helikon/pull/439))

### Upgrade notes

- This change is replay-breaking for a Temporal run that is in progress. It affects a run with a `ToolChoice::None` model turn that holds a tool call and that already scheduled the tool activity. On replay, `transition` now fails the run at that turn, so Temporal reports a non-determinism error. Bedrock runs are not affected.
- Before the upgrade, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the crate docs.
- The new `AgentError::ToolCallsForbidden` arrives on Temporal as `AgentError::Other` with the same text.

## [0.8.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.8.0...paigasus-helikon-runtime-temporal-v0.8.1) - 2026-12-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.8.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.8...paigasus-helikon-runtime-temporal-v0.8.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Requires paigasus-helikon-core 0.9. No change to this crate's API. Upgrade all workers together: the event history now holds `ModelUsage` events.

## [0.7.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.7...paigasus-helikon-runtime-temporal-v0.7.8) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.7.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.6...paigasus-helikon-runtime-temporal-v0.7.7) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.7.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.5...paigasus-helikon-runtime-temporal-v0.7.6) - 2026-11-28

### Fixed

- *(core)* SMA-870 fail a model turn that ends with malformed output ([#410](https://github.com/SMK1085/paigasus-helikon/pull/410))

### Upgrade notes

- This release has no code change in this crate. The `paigasus-helikon-core` 0.8.7 loop rule for `FinishReason::MalformedOutput` changes `transition`, which runs in workflow code.
- Replay of an old history is safe. An old history holds the raw value as `FinishReason::Other(..)`, for example `Other("malformed_tool_use")`. Provider code does not run on replay. A new worker replays the old value with the `Other` rule, so the commands do not change.
- An old workflow worker cannot decode a new `call_model` result that holds `MalformedOutput`. The SDK returns `ActivityExecutionError::Serialization`, and the run completes as failed with a message that starts with `Payload conversion failed`. It does not retry and does not wait for a new worker. This occurs only when `call_model` ran on a new worker, got a malformed stop, and the next workflow task ran on an old worker.
- An old activity worker still sends `Other(..)` for a malformed stop. Until you upgrade every activity worker, a new workflow worker runs those turns with the old rule.
- After the upgrade, a run that gets a malformed stop fails at that turn, or the loop repairs the turn on the structured-output finalizing turn if its tool call arguments parse. Before, the run ran the tool calls or ended as a success.
- A malformed turn now fails the run with `AgentError::Other`. The text is the text of `AgentError::ToolCallsNotRun` or `AgentError::MalformedModelTurn`.
- If the tool call arguments of a malformed turn are not complete JSON, the `call_model` activity fails with the reassembly text. The local driver gives the `ToolCallsNotRun` text.
- Upgrade every worker before new runs start. During a rolling upgrade, a malformed stop can end a run with a `Payload conversion failed` error. To prevent this, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the crate docs.

## [0.7.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.4...paigasus-helikon-runtime-temporal-v0.7.5) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.7.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.3...paigasus-helikon-runtime-temporal-v0.7.4) - 2026-11-28

### Fixed

- *(core)* SMA-864 do not run tool calls from a cut or filtered model turn ([#406](https://github.com/SMK1085/paigasus-helikon/pull/406))

### Upgrade notes

- The core rule that a `Length` or `ContentFilter` turn with tool calls fails the run is replay-breaking for a Temporal run that is in progress. On replay, `transition` fails the run at that turn, so Temporal reports a non-determinism error.
- Before the upgrade, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the crate docs.
- Such a turn now fails the run with `AgentError::Other`. The text is the text of `AgentError::ToolCallsNotRun`. Before, the runtime ran the tool calls.
- If the tool call arguments are not complete JSON, or the stream has no `Finish`, the `call_model` activity fails with the reassembly text.

## [0.7.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.2...paigasus-helikon-runtime-temporal-v0.7.3) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.7.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.1...paigasus-helikon-runtime-temporal-v0.7.2) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.7.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.7.0...paigasus-helikon-runtime-temporal-v0.7.1) - 2026-11-21

### Fixed

- *(core)* SMA-621 refuse a turn with parallel blank call_id tool calls ([#378](https://github.com/SMK1085/paigasus-helikon/pull/378))

## [0.7.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.6.0...paigasus-helikon-runtime-temporal-v0.7.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Upgrade notes

- Requires `paigasus-helikon-core` 0.8 (`ToolDef` is now `#[non_exhaustive]`; see the core CHANGELOG).
- A `call_model` activity input now can carry `provider_types`. A worker older than this version decodes it but drops the field, so that turn sends the generic tool entry.

## [0.6.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.5.5...paigasus-helikon-runtime-temporal-v0.6.0) - 2026-11-21

### Breaking changes

- This version replaces `0.5.5`. Version `0.5.5` requires `paigasus-helikon-core` 0.7, but it was released as a patch, so `cargo update` gave it to users who stay on core 0.6. Version `0.5.5` is yanked. The content of this version is the same as `0.5.5`.
- This version requires `paigasus-helikon-core` 0.7. If you stay on core 0.6, use `0.5.4`, the last version for core 0.6. A requirement cannot select a version below its minimum, so if your requirement is higher than `0.5.4` (for example a requirement that `cargo add` wrote for a yanked version), change it to `"0.5.4"` first, then run `cargo update`.
- If you already use core 0.7, change your requirement on `paigasus-helikon-runtime-temporal` to `"0.6"`. If you do not, and your requirement allows the core 0.6 versions (for example `"0.5"`), `cargo update` moves you back to the core 0.6 build after the yank, and your build has two copies of core.

## [0.5.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.5.4...paigasus-helikon-runtime-temporal-v0.5.5) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.5.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.5.3...paigasus-helikon-runtime-temporal-v0.5.4) - 2026-11-20

### Added

- *(core)* SMA-804 add a turn-boundary checkpoint to runcontext ([#346](https://github.com/SMK1085/paigasus-helikon/pull/346))
- *(core)* SMA-803 add deferred tool calls ([#344](https://github.com/SMK1085/paigasus-helikon/pull/344))

## [0.5.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.5.2...paigasus-helikon-runtime-temporal-v0.5.3) - 2026-11-12

### Other

- updated the following local packages: paigasus-helikon-core

## [0.5.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.5.1...paigasus-helikon-runtime-temporal-v0.5.2) - 2026-09-27

### Other

- *(runtime-temporal)* SMA-516 cover run_streamed's terminal synthesis with runner-level tests ([#273](https://github.com/SMK1085/paigasus-helikon/pull/273))

## [0.5.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.5.0...paigasus-helikon-runtime-temporal-v0.5.1) - 2026-09-25

### Added

- *(runtime-temporal)* SMA-623 build without a system protoc by compiling temporal protos with protox ([#269](https://github.com/SMK1085/paigasus-helikon/pull/269))

## [0.5.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.4.6...paigasus-helikon-runtime-temporal-v0.5.0) - 2026-09-07

### Changed

- **[breaking]** *(deps)* SMA-622 moved the whole `temporalio-*` family from 0.7 to
  1.0.0 (`temporalio-sdk`, `-client`, `-common`, `-macros`, `-workflow`) plus
  `temporalio-sdk-core` 0.9.0. The split is not a choice: `temporalio-sdk` 1.0.0
  declares an **exact** pin `temporalio-sdk-core = "=0.9.0"`, so 0.9.0 is what 1.0.0
  asks for rather than a crate left behind.
- **[breaking]** **Consumers must move to `temporalio-client` 1.x.** This crate takes a
  connected `temporalio_client::Client` in its public API
  (`TemporalAgentWorkerBuilder::client`, `TemporalRunner::new`), so a downstream still on
  `temporalio-client = "0.7"` will fail to compile with an opaque type mismatch. This is
  why the release is a minor bump rather than the patch a plain `chore(deps)` would have
  produced — a patch is *compatible* within `0.4.x` and would have been picked up
  silently by `cargo update`.
- Migrated off the deprecated `Runtime::new_assume_tokio` to `Runtime::from_current_tokio`.
  Beyond the rename, 1.0 turns a documented panic on "no active Tokio runtime" into a
  typed `RuntimeError::NoCurrentTokioRuntime`; `WorkerBuildError::Runtime`'s message text
  changes accordingly. **This is caller-visible:** building a worker with no active Tokio
  runtime previously panicked, and now returns
  `Err(WorkerBuildError::Runtime)` instead. `TemporalAgentWorkerBuilder::build()` keeps
  its `Result` return type, so the signature is unchanged — but a caller relying on the
  panic (or on `catch_unwind`) will now take the error path.

### Upgrade notes

- **Activity input encoding is still not a replay hazard.** Re-verified against
  `temporalio-sdk-core-0.9.0`: `on_activity_task_scheduled` is byte-identical to the 0.7.0
  body and still compares only an activity's `id` and `type`, never its payloads.
  Activity and workflow *type name* derivations are unchanged too, so registered names are
  stable across this bump. (Supersedes the "Verified against `temporalio-* = 0.5.0`" note
  under 0.3.0; the standing obligation is recorded in the crate docs.)
- **A mixed 0.7/1.0 worker fleet is not proven safe.** Nothing in CI replays a
  0.7-written history on a 1.0 worker — the integration suite starts a fresh server, so it
  only ever replays its own 1.0 histories. Prefer draining in-flight runs across this
  upgrade, or use a blue-green task queue.
- No payload wire-format change affects this crate's activity or workflow payloads. 1.0
  added a `WellKnownType` encoding that sends top-level `Vec<u8>` as `binary/plain` rather
  than JSON. Every **activity and workflow** payload type here resolves to `None` under it
  and is therefore untouched. The one exception is `ActivityContext::record_heartbeat`,
  which sends a top-level `Vec::<u8>::new()` and so does change encoding — from an empty
  JSON body to an empty `binary/plain` one. That payload is liveness signalling only and
  is never read back, so the change is inert.
- No MSRV change: `temporalio-sdk` 1.0.0 declares a `1.92.0` floor, below the workspace's
  `1.94`.

## [0.4.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.4.5...paigasus-helikon-runtime-temporal-v0.4.6) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.4.4...paigasus-helikon-runtime-temporal-v0.4.5) - 2026-08-23

### Other

- *(workflows)* SMA-581 gate the published markdown surfaces with markdownlint-cli2 ([#220](https://github.com/SMK1085/paigasus-helikon/pull/220))

## [0.4.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.4.3...paigasus-helikon-runtime-temporal-v0.4.4) - 2026-08-22

### Added

- *(core)* SMA-568 adopt paigasus:: tracing targets in core and the runtimes ([#216](https://github.com/SMK1085/paigasus-helikon/pull/216))

## [0.4.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.4.2...paigasus-helikon-runtime-temporal-v0.4.3) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.4.1...paigasus-helikon-runtime-temporal-v0.4.2) - 2026-08-18

### Other

- *(deps)* SMA-549 migrate the temporalio stack from 0.5 to 0.7 ([#205](https://github.com/SMK1085/paigasus-helikon/pull/205))

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.4.0...paigasus-helikon-runtime-temporal-v0.4.1) - 2026-08-16

### Added

- *(core)* SMA-515 add terminal_event and From<RunInterrupt> for RunError ([#195](https://github.com/SMK1085/paigasus-helikon/pull/195))

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.3.1...paigasus-helikon-runtime-temporal-v0.4.0) - 2026-08-14

### Added

- *(core)* SMA-422 hoist the terminal-vs-cancel precedence resolver into core ([#193](https://github.com/SMK1085/paigasus-helikon/pull/193))

## [0.3.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.3.0...paigasus-helikon-runtime-temporal-v0.3.1) - 2026-08-07

### Other

- *(workflows)* SMA-457 add temporal-it and agentcore-image integration jobs ([#181](https://github.com/SMK1085/paigasus-helikon/pull/181))

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.2.2...paigasus-helikon-runtime-temporal-v0.3.0) - 2026-08-07

### Added

- *(runtime-temporal)* [**breaking**] SMA-484 remove the pre-envelope activity-input decode arms ([#180](https://github.com/SMK1085/paigasus-helikon/pull/180))

### Changed

- *(runtime-temporal)* SMA-484 activity inputs are **envelope-only**
  - The pre-envelope positional decode arms are removed. A worker on this version that **is** handed one of those payloads logs at `ERROR` and fails the attempt with a decode error naming the activity, the payload count, and the recovery version, rather than executing it.
  - No public Rust API change — the envelope types are crate-internal. The break is on the wire only.

### Upgrade notes

- **Upgrading from 0.2.0 or 0.2.1 requires a stop at 0.2.2.** That release decodes both the envelope and those two releases' pre-envelope positional shapes, so it is the migration bridge: land the fleet on 0.2.2, **drain in-flight runs while it is there**, then take this version. *Drain* means every workflow execution on the task queue has reached a terminal state — not merely that new runs have been paused.
- **0.1.x cannot use the bridge.** 0.2.2 decodes the 0.2.0/0.2.1 arities specifically; only `call_model`'s 2-payload shape happens to be unchanged since 0.1.x. A 0.1.x `render_instructions` task (1 payload) and `invoke_tool` task (2 payloads) both fail closed on 0.2.2 as well, so a 0.1.x fleet must drain or terminate its in-flight runs outright rather than hopping through 0.2.2. The decode error's own wording says "0.2.1 and earlier" because it describes the shape that arrived, not the supported upgrade path.
- **0.2.2 ↔ this version is compatible in both directions for activity inputs.** Both encode and decode the envelope, so a rolling 0.2.2 → 0.3.0 upgrade needs no drain on account of this change. (Scope: activity inputs. `WorkflowInput` and activity outputs are unchanged here and carry their own compatibility story.)
- **If a worker on this version meets a pre-envelope task anyway**, the attempt fails *retryably* and Temporal re-dispatches it. Any 0.2.2 worker still polling the queue will decode and execute it — so the recovery is to re-join one, let in-flight runs drain, then remove it. For a run that cannot be drained in an acceptable window, use a blue-green task queue or terminate the execution.
- **Do not expect the failure to self-terminate.** `render_instructions` is built with no retry policy, so the server default of unlimited attempts applies, and `WorkflowInput::timeout_ms` is `None` unless set. On a default configuration the retry loop is unbounded and recovery is operator action. The opposite hazard also applies: a **finite** `maximum_attempts` on `model_retry_policy` / `tool_retry_policy` does bound the retry, so on a `call_model` / `invoke_tool` rejection the window to re-join a 0.2.2 worker can be seconds — see [docs.rs, § "Upgrade Discipline and Determinism"](https://docs.rs/paigasus-helikon-runtime-temporal) for all four bounds.
- **Rolling back below 0.2.2 still requires a drain**, unchanged: a queued envelope payload is frozen in history and re-delivered on every retry. Rolling back to 0.2.2 is safe.

## [0.2.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.2.1...paigasus-helikon-runtime-temporal-v0.2.2) - 2026-08-07

### Added

- *(runtime-temporal)* SMA-462 replace positional activity inputs with a versionable envelope ([#176](https://github.com/SMK1085/paigasus-helikon/pull/176))

### Changed

- *(runtime-temporal)* SMA-462 activity inputs are now a **single self-describing envelope payload**
  - `render_instructions`, `call_model` and `invoke_tool` each take one JSON-object payload instead of positional arguments. Workers on this version also decode the previous pre-envelope positional shapes from 0.2.0 or 0.2.1 specifically, so activity tasks queued by a worker on either of those two versions execute normally. 0.1.x is outside the support window: its `render_instructions` and `invoke_tool` shapes fail closed with a decode error rather than being silently misread.
  - No public Rust API change — the envelope types are crate-internal.
  - Future additive changes to an activity's input are now compatible in both directions (unknown fields ignored, absent fields defaulted). This is scoped to the envelope's own field set: it does **not** cover the `paigasus-helikon-core` types nested inside them (`ModelRequest`, `ToolCallRequest`) or activity outputs.

### Upgrade notes

- **Upgrade one release at a time**, and keep the mixed-fleet window short. A 0.2.1-and-earlier worker handed one of the new envelope payloads cannot decode it; it fails the attempt retryably and Temporal re-dispatches until a worker on this version takes it. Four things bound that recovery: a finite `maximum_attempts` on `model_retry_policy` / `tool_retry_policy` can be exhausted; `WorkflowInput::timeout_ms` interrupts the run regardless of retry policy; a terminal `render_instructions` failure ends the run outright; and exhausted `invoke_tool` retries are folded into a tool-error result fed to the model rather than failing loudly.
- **Prefer draining in-flight runs before this upgrade**, or ensure retry caps are unlimited and run deadlines generous for the duration of the rollout. Blue-green task queues remain available.
- **Rolling back requires a drain.** Once a worker on this version has queued an envelope-shaped activity task, that payload is frozen in the `ActivityTaskScheduled` event and every retry re-delivers it; a rollback to 0.2.1 and earlier leaves those activities undecodable until the run deadline.
- Activity input encoding is **not** a replay hazard: Temporal's replay check compares an activity's id and type only, never its input payloads. Verified against `temporalio-* = 0.5.0`; re-verify on any SDK bump.

## [0.2.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.2.0...paigasus-helikon-runtime-temporal-v0.2.1) - 2026-07-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.1.1...paigasus-helikon-runtime-temporal-v0.2.0) - 2026-07-09

### Added

- *(runtime-temporal)* SMA-455 add worker-side posture, ctx seed, and heartbeats ([#139](https://github.com/SMK1085/paigasus-helikon/pull/139))

### Added

- *(runtime-temporal)* SMA-455 worker-side posture configuration, request-scoped `Ctx` seed, and opt-in heartbeats
  - `worker::WorkerPosture<Ctx>` — a grouped builder for the nine posture knobs `RunContext` already exposes (permission mode, deny/allow/guard rules, permission policy, approval handler, default guards, output redaction, extra secrets), set via `TemporalAgentWorkerBuilder::posture(...)`; `WorkerPosture::default()` reproduces the v0 fixed defaults exactly, so a worker that never calls `.posture(...)` behaves byte-for-byte as before
  - `TemporalAgentWorkerBuilder::with_seeded_ctx` / `::try_with_seeded_ctx` — seeded `Ctx` factories that reconstitute the per-run context from a client-supplied `serde_json::Value` seed; `try_with_seeded_ctx` maps a rejected seed to a **non-retryable** activity failure (fail-fast on a malformed/hostile seed) rather than a silent default identity
  - `runner::TemporalRunnerConfig::with_ctx_seed` — attaches the request-scoped seed on the client side; threaded through `payloads::WorkflowInput::ctx_seed` (new, `#[serde(default)]`, public field)
  - `TemporalAgentWorkerBuilder::heartbeat_interval` — opt-in liveness heartbeats on the `call_model`/`invoke_tool` activities (floored to 1s; sets `heartbeat_timeout = 2 × interval` on those two activities only), speeding up crash reclamation; off by default
  - No new re-exports — build a `WorkerPosture` by importing `PermissionMode` / `DenyRule` / `AllowRule` / `GuardRule` / `PermissionPolicy` / `ApprovalHandler` from `paigasus-helikon-core` directly

### Upgrade notes

- The wire additions above are **additive by construction**: `WorkflowInput::ctx_seed` is `#[serde(default)]`, so a payload serialized by a pre-SMA-455 worker still deserializes; the changed `render_instructions`/`invoke_tool` activity-input shape only affects **newly-scheduled** activities (an already-completed activity replays its recorded result from history, it does not re-execute). This is a reasoned claim, not a guarantee proven against every upgrade path — **drain-before-upgrade / blue-green task queues remain the conservative, recommended path** for any worker-version bump, same as before this release.
- Manually validated via the crate's unit test suite (seed round-trip, default-equivalence, fail-fast-on-bad-seed, heartbeat wiring); no automated live-Temporal determinism/replay check for the new activity-input shape ships in this release.

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-runtime-temporal-v0.1.0...paigasus-helikon-runtime-temporal-v0.1.1) - 2026-07-07

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-runtime-temporal-v0.1.0) - 2026-07-06

### Added

- *(runtime-temporal)* SMA-332 initial real implementation: Temporal-backed durable `Runner`
  - `TemporalRunner` implementing `paigasus-helikon-core`'s `Runner` trait — agent runs execute as a deterministic Temporal workflow, replayed from history on resumption, resuming from the last completed activity after a worker crash
  - `TemporalAgentWorker` builder — registers `LlmAgent`s onto a task queue, serving the agent-loop workflow and its activities
  - Pure durable loop driver decoupling agent-loop decisions from Temporal's workflow-context APIs, enabling deterministic replay
  - Per-activity timeout overrides on the worker builder
  - Registration fails fast (`RegistrationError`) on hooks, guardrails, and handoffs — not supported by the v0 constraint set; nested agent-as-tool is permitted but runs non-durably inside its tool activity
  - Worker-side posture: the worker fabricates its own `RunContext` rather than accepting one from the client, and applies fixed safe defaults (redaction on, destructive-effect guards on); worker-side posture configuration is future work
  - Env-gated live integration suite (`TEMPORAL_TEST_SERVER`) covering crash-resume, cancellation with partial transcripts, session persistence, and model error handling

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-runtime-temporal-v0.0.0) - 2026-05-17

### Added

- *(runtime)* SMA-304 add tokio, axum, temporal, agentcore runtime stubs

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
