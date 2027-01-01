//! Temporal-backed durable runtime for the Paigasus Helikon AI SDK.
//!
//! A [`Runner`](paigasus_helikon_core::Runner) implementation that makes agent runs durable through
//! [Temporal](https://temporal.io). Each run becomes a workflow, each model invocation and tool call
//! becomes an activity, and the agent loop is reconstructed via deterministic replay of the
//! workflow's history. A crash mid-run resumes from the last completed activity, recovering events
//! and run state automatically.
//!
//! # Quick start
//!
//! **Requires `temporalio-client` 1.x.** This crate takes a connected
//! `temporalio_client::Client` in its public API
//! ([`worker::TemporalAgentWorkerBuilder::client`], [`runner::TemporalRunner::new`]), so
//! your crate must depend on the same major: `cargo add temporalio-client@1`. A
//! mismatched major surfaces as an opaque type mismatch, not a helpful error.
//!
//! Start a local dev server:
//!
//! ```bash
//! temporal server start-dev
//! ```
//!
//! Start a worker that registers your agent and serves its activities on a
//! task queue (`NullModel` stands in for any [`Model`](paigasus_helikon_core::Model)
//! impl — e.g. an OpenAI/Anthropic provider crate's model):
//!
//! ```no_run
//! # struct NullModel;
//! # #[async_trait::async_trait]
//! # impl paigasus_helikon_core::Model for NullModel {
//! #     async fn invoke(
//! #         &self,
//! #         _request: paigasus_helikon_core::ModelRequest,
//! #         _cancel: paigasus_helikon_core::CancellationToken,
//! #     ) -> Result<
//! #         futures_core::stream::BoxStream<
//! #             'static,
//! #             Result<paigasus_helikon_core::ModelEvent, paigasus_helikon_core::ModelError>,
//! #         >,
//! #         paigasus_helikon_core::ModelError,
//! #     > {
//! #         let events: Vec<
//! #             Result<paigasus_helikon_core::ModelEvent, paigasus_helikon_core::ModelError>,
//! #         > = vec![];
//! #         Ok(Box::pin(futures_util::stream::iter(events)))
//! #     }
//! #     fn capabilities(&self) -> paigasus_helikon_core::ModelCapabilities {
//! #         paigasus_helikon_core::ModelCapabilities::default()
//! #     }
//! # }
//! use std::sync::Arc;
//!
//! use paigasus_helikon_core::LlmAgent;
//! use paigasus_helikon_runtime_temporal::worker::TemporalAgentWorker;
//! use temporalio_client::{Client, ClientOptions, Connection, ConnectionOptions};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     // Connect to the Temporal server (`temporal server start-dev` locally).
//!     let target = url::Url::parse("http://localhost:7233")?;
//!     let connection = Connection::connect(ConnectionOptions::new(target).build()).await?;
//!     let client = Client::new(connection, ClientOptions::new("default").build())?;
//!
//!     let agent = Arc::new(
//!         LlmAgent::builder::<()>()
//!             .name("assistant")
//!             .model(NullModel)
//!             .build(),
//!     );
//!
//!     // Registration fails fast if the agent uses hooks, guardrails, or
//!     // handoffs (unsupported in v0 — see below). Serves until shutdown.
//!     TemporalAgentWorker::builder::<()>()
//!         .task_queue("helikon-agents")
//!         .client(client)
//!         .with_ctx(|| ())
//!         .register(agent)?
//!         .build()?
//!         .run()
//!         .await?;
//!     Ok(())
//! }
//! ```
//!
//! Then, from any client process, run the agent durably through
//! [`runner::TemporalRunner`] — the run executes on the worker serving the
//! task queue; client-side, the runner needs the agent definition only for
//! its name and session semantics:
//!
//! ```no_run
//! # struct NullModel;
//! # #[async_trait::async_trait]
//! # impl paigasus_helikon_core::Model for NullModel {
//! #     async fn invoke(
//! #         &self,
//! #         _request: paigasus_helikon_core::ModelRequest,
//! #         _cancel: paigasus_helikon_core::CancellationToken,
//! #     ) -> Result<
//! #         futures_core::stream::BoxStream<
//! #             'static,
//! #             Result<paigasus_helikon_core::ModelEvent, paigasus_helikon_core::ModelError>,
//! #         >,
//! #         paigasus_helikon_core::ModelError,
//! #     > {
//! #         let events: Vec<
//! #             Result<paigasus_helikon_core::ModelEvent, paigasus_helikon_core::ModelError>,
//! #         > = vec![];
//! #         Ok(Box::pin(futures_util::stream::iter(events)))
//! #     }
//! #     fn capabilities(&self) -> paigasus_helikon_core::ModelCapabilities {
//! #         paigasus_helikon_core::ModelCapabilities::default()
//! #     }
//! # }
//! use paigasus_helikon_core::{AgentInput, LlmAgent, RunConfig, RunContext, Runner};
//! use paigasus_helikon_runtime_temporal::runner::{TemporalRunner, TemporalRunnerConfig};
//! use temporalio_client::{Client, ClientOptions, Connection, ConnectionOptions};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let target = url::Url::parse("http://localhost:7233")?;
//!     let connection = Connection::connect(ConnectionOptions::new(target).build()).await?;
//!     let client = Client::new(connection, ClientOptions::new("default").build())?;
//!
//!     let agent = LlmAgent::builder::<()>()
//!         .name("assistant")
//!         .model(NullModel)
//!         .build();
//!
//!     let runner = TemporalRunner::new(client, TemporalRunnerConfig::new("helikon-agents"));
//!     let result = runner
//!         .run(
//!             &agent,
//!             RunContext::ephemeral(()),
//!             AgentInput::from_user_text("Hello!"),
//!             RunConfig::default(),
//!         )
//!         .await?;
//!     println!("{}", result.final_output);
//!     Ok(())
//! }
//! ```
//!
//! # Live Events
//!
//! [`Runner::run_streamed`](paigasus_helikon_core::Runner::run_streamed) does not wait for the run.
//! It reads the session and returns. The stream then gives you the events while the workflow runs.
//! The events and their order are the same as in a buffered run. The exception is a fleet with workers
//! of different versions (see
//! [Upgrade Discipline and Determinism](#upgrade-discipline-and-determinism)). The runner tries to
//! write the session before the stream shows the terminal event. It logs a failed write and does not
//! return the error.
//!
//! ## What you see
//!
//! The events arrive for each turn, not for each token:
//!
//! - There are no token, reasoning or tool call deltas.
//! - The tool calls of a turn arrive after its model call. The tool results of a turn arrive together,
//!   after the slowest tool.
//! - A run with only one model call shows almost no progress before its end.
//!
//! ## Cost
//!
//! The runner polls the workflow with a query. A query adds nothing to the history, but a worker must
//! answer it. If the workflow is not in the cache of that worker, the worker replays its history first.
//! A worker also holds the event log two times for each cached workflow.
//!
//! ## Configuration
//!
//! The poll interval starts at 250 ms. It doubles while no new events arrive, up to 2 s. New events set
//! it back to 250 ms.
//!
//! - [`runner::TemporalRunnerConfig::with_live_poll_interval`] changes the two limits.
//! - [`runner::TemporalRunnerConfig::without_live_events`] turns live events off. `run_streamed` then
//!   returns only after the end of the run and the session write.
//!
//! `run` does not poll.
//!
//! ## When live delivery fails
//!
//! A failed query does not fail the run and does not delay its result. The runner tries again after a
//! temporary error. It stops the polls after a permanent error, for example a missing permission. It
//! also stops after three failures of the worker in sequence. It then logs a warning, and the other
//! events arrive at the end of the run.
//!
//! The workflow can also fail, for example when an operator terminates it. The stream then ends with
//! one `RunFailed`, and the session gets only the user message. You can thus see events that the
//! session does not hold. The same occurs if the runner cannot read the outcome (see
//! [Server Outages](#server-outages)). The workflow can then still run.
//!
//! In this table, "new" is a version of this crate with live events. "Old" is an earlier version.
//!
//! | Client | Worker | Stream |
//! |---|---|---|
//! | new | new | live |
//! | new | old | buffered; one warning after three failed queries, none in a shorter run |
//! | old | new | buffered |
//! | new | mixed | live, or buffered after three failed queries in sequence; a gap or a duplicate is possible if the workers record different events |
//!
//! ## A dropped stream does not stop the run
//!
//! If you drop the stream, the run continues. The runner stops the polls, waits for the result and
//! tries to write the session. To stop the run, cancel the token of the
//! [`RunContext`](paigasus_helikon_core::RunContext). Set
//! [`RunConfig::timeout`](paigasus_helikon_core::RunConfig::timeout) to limit the time of a run. A
//! timeout around the `run_streamed` call does not limit it.
//!
//! The runner tries a failed cancel request again. It stops after a period of permanent answers of
//! the server, for example a missing permission. This period is the limit of one outage (see
//! [The limit](#the-limit)), but not less than 30 s. A temporary error starts this period again. At
//! its end, the runner logs a warning, and the run continues.
//!
//! - Your process and its Tokio runtime must stay alive until the run ends. If they stop, the workflow
//!   continues, but the session gets no write.
//! - The run can write the session after the drop. A session still permits only one writer at a time.
//!   Only a read to the end of the stream tells you that the write attempt is done.
//!
//! The runner keeps your `RunContext` until the end of the run. A guard in your user context, for
//! example a `DropGuard` of the cancel token, thus drops after the run and not with the stream.
//! At the end of the stream, the runner holds no reference to the session or to the `RunContext`.
//!
//! `TokioRunner` is different: a dropped stream stops its run.
//!
//! # Server Outages
//!
//! A failed wait for the result does not tell how the workflow ended. The runner thus probes the
//! server, and waits again after a successful probe. This applies to
//! [`Runner::run`](paigasus_helikon_core::Runner::run) and to
//! [`Runner::run_streamed`](paigasus_helikon_core::Runner::run_streamed). An outage that is shorter
//! than the limit does not change the result, the session or the events of the stream. But the events
//! can arrive later, at the end of the run.
//!
//! ## The limit
//!
//! The limit of one outage is 5 minutes.
//! [`runner::TemporalRunnerConfig::with_outage_limit`] changes it.
//!
//! - The limit starts at the first error.
//! - It applies to one outage, not to the sum of all outages. A wait of 10 s or more ends an outage,
//!   and the next error starts a new limit. If each wait fails after 10 s or more and the probes
//!   succeed, the runner thus continues with no limit. Set your own timeout for such a case.
//! - It does not stop a wait in progress. A shorter wait does not end the outage, so the run can
//!   end up to 10 s after the limit.
//! - `Duration::ZERO` turns this function off. The runner then waits one time, with the retry options
//!   of the connection.
//!
//! Two errors can end the run before the limit. A result that the client cannot read ends it at once.
//! A server that does not know the workflow ends it after 30 s of such answers.
//!
//! With the [`claim_check`], a transient blob store error while the client reads the result does not
//! end the run at once. The runner tries again, and gives up with `RunOutcomeUnknown` (limit
//! reached) when the store has failed for the outage limit. A limit of zero turns this off. For a
//! live events query, a transient store error on the client side makes the runner poll again. If
//! the worker cannot store the query page, the query fails on the worker. The runner counts that as
//! a failed handler, and after 3 such failures in sequence the live events stop. The events then
//! arrive at the end of the run.
//!
//! **An outer timeout can lose data.** If it drops the future of `run`, or of a buffered
//! `run_streamed`, you lose the workflow id, the run id and the session write. The workflow can still
//! run.
//!
//! ## What you get
//!
//! If the runner cannot read how the workflow ended, the error is
//! [`error::RunOutcomeUnknown`]. It has the workflow id, the run id and a reason.
//!
//! | Call | Error |
//! |---|---|
//! | `run` | `RunError::Other`, which holds the type |
//! | `run_streamed`, then `collect` | `RunError::Other`, which holds the type |
//! | `run_streamed`, then `collect_typed` | `AgentError::Other`, which holds the type |
//! | the events of the stream | one `RunFailed`. Its text holds the ids. The type is not available. |
//!
//! ```no_run
//! use paigasus_helikon_core::{Agent, AgentInput, RunConfig, RunContext, Runner};
//! use paigasus_helikon_runtime_temporal::error::RunOutcomeUnknown;
//! use paigasus_helikon_runtime_temporal::runner::TemporalRunner;
//!
//! async fn run_once(runner: &TemporalRunner, agent: &dyn Agent<()>) {
//!     let result = runner
//!         .run(
//!             agent,
//!             RunContext::ephemeral(()),
//!             AgentInput::from_user_text("Hello!"),
//!             RunConfig::default(),
//!         )
//!         .await;
//!     if let Err(error) = &result {
//!         if let Some(unknown) = RunOutcomeUnknown::from_run_error(error) {
//!             // Examine this workflow before you start a new run.
//!             eprintln!(
//!                 "workflow {}, run {:?}, reason {:?}",
//!                 unknown.workflow_id(),
//!                 unknown.run_id(),
//!                 unknown.reason()
//!             );
//!         }
//!     }
//! }
//! # fn main() {}
//! ```
//!
//! **Do not start a new run before you examine the workflow.** The workflow can still run. A new run
//! can thus run the tools two times.
//!
//! The session then holds only the user message of this run. It does not hold the live events that
//! the stream gave. The runner does not cancel the workflow.
//!
//! ## Cancel and timeout
//!
//! A cancel and [`RunConfig::timeout`](paigasus_helikon_core::RunConfig::timeout) do not make the
//! wait shorter.
//!
//! - The runner cannot know if the server got a cancel request. At the limit, the error is
//!   `RunOutcomeUnknown`, not `Cancelled`.
//! - `RunConfig::timeout` is a timer in the workflow. A call can thus return later than this
//!   timeout.
//!
//! ## A silent server
//!
//! A server can keep a connection open and send no data. The runner then gets the first error late,
//! and the limit starts only at this error. If the limit is not zero, each wait has three SDK tries.
//! For a server that still accepts connections, the first error comes at these times:
//!
//! - With the default keep-alive of the client, after up to 135 s.
//! - Without keep-alive, after up to 70 s.
//!
//! If the network drops all packets, the first error can come later. The later tries then also wait
//! for the TCP connect, up to the timeout of the operating system. Thus set
//! `ConnectionOptions::connect_timeout` on your connection. It limits this time. Without it, a probe
//! can also wait for an old connect attempt.
//!
//! ## Permissions
//!
//! The runner reads the workflow history to wait, and it describes the workflow to probe. Its role
//! thus needs the permission for `GetWorkflowExecutionHistory` and for `DescribeWorkflowExecution`.
//! The server gives the two calls the same access level.
//!
//! - A role with no permission to read the history gets its error at the limit, not at once.
//! - A custom authorizer can permit only the history call. Each probe then fails, and an outage ends
//!   the run at the limit.
//!
//! # v0 Constraint Set
//!
//! The durable Temporal runtime v0 explicitly does not support:
//!
//! - **Hooks** (`on_turn_started`, `on_model_response`, etc.) — arbitrary async code cannot be
//!   made deterministic inside the workflow. Running hooks in activities is deferred past v0.
//! - **Handoffs** (`NextAction::Handoff`) — the agent loop cannot hand off to another system while
//!   remaining durable. Handoffs are rejected at registration time with a descriptive error.
//! - **Guardrails** (input/output validation) — running guardrail logic inside the deterministic
//!   workflow is not yet supported. Guardrails are rejected at registration time.
//! - **Nested agents** (agent-as-tool) — while the tool call executes and completes, the nested
//!   agent's run is opaque to Temporal's durability (not itself durable). The nested run may
//!   complete but the outer run sees it as a black-box activity result, not as a durable workflow.
//!
//! The first three — hooks, handoffs, and (input/output) guardrails — are detected during agent
//! registration (via [`worker::TemporalAgentWorkerBuilder::register`]) and rejected with a
//! descriptive [`worker::RegistrationError`], failing fast rather than silently skipping
//! unsupported features. Nested agent-as-tool runs are **permitted** — registration succeeds —
//! but the nested run executes non-durably inside its tool activity: a crash-retry of that
//! activity re-executes the entire nested run from scratch.
//!
//! # Worker-Side Posture and Security Boundary
//!
//! The agent's [`RunContext`](paigasus_helikon_core::RunContext) (`Ctx` generic type) is not
//! serializable and does not cross the client→worker boundary. For every tool-call activity, the
//! **worker fabricates a fresh `RunContext::ephemeral(ctx).with_cancel(...)`** from its configured
//! context factory, then applies its configured [`worker::WorkerPosture`].
//!
//! ## Configuring the posture
//!
//! [`worker::WorkerPosture`] groups the nine posture knobs
//! [`RunContext`](paigasus_helikon_core::RunContext) already exposes — permission mode,
//! deny/allow/guard rules, a permission policy, an approval handler, the built-in
//! guards, output redaction, and `extra_secrets` — into one value, set via
//! [`worker::TemporalAgentWorkerBuilder::posture`]. **`WorkerPosture::default()` follows the
//! defaults of `RunContext`**: [`PermissionMode::Default`](paigasus_helikon_core::PermissionMode)
//! with no `permission_policy` installed, the always-on built-in guards, `redact_output = true`
//! (secrets sourced from the worker process's own environment plus an empty `extra_secrets` list),
//! and no deny/allow/guard rules. The destructive guards read `rm -rf /` and `rm -rf ~`, writes
//! under protected system paths, and writes to `.git`, `.ssh` and `.env*`. The privilege guard
//! reads `sudo`, `doas`, `su`, `pkexec` and `run0`. A guard asks, so without an
//! `approval_handler` the call is denied. **A worker that never calls `.posture(...)` thus gets
//! the privilege guard too.** Loosen or extend that baseline via `with_permission_mode`,
//! `with_deny_rules`, `with_allow_rules`, `with_guard_rules`,
//! `with_permission_policy`, `with_approval_handler`, `without_default_guards`,
//! `without_output_redaction`, and `with_extra_secrets`.
//!
//! **None of the caller's own `RunContext` configuration propagates to the worker.** The
//! following caller-side posture fields never cross the client→worker boundary, regardless of the
//! worker's posture configuration: deny/allow/guard rules, `default_guards`, `redact_output`, the
//! permission mode and policy, the approval handler, and `extra_secrets`. The worker's configured
//! posture is authoritative for every tool
//! call executed in the activity — a client cannot loosen it by configuring its own `RunContext`
//! differently.
//!
//! ## The request-scoped `Ctx` seed
//!
//! A client may attach an explicit, opt-in seed — [`runner::TemporalRunnerConfig::with_ctx_seed`]
//! — that crosses the client→worker boundary as a plain `serde_json::Value`, recorded in
//! [`payloads::WorkflowInput::ctx_seed`]. On the worker side,
//! [`worker::TemporalAgentWorkerBuilder::with_seeded_ctx`] /
//! [`worker::TemporalAgentWorkerBuilder::try_with_seeded_ctx`] reconstitute the per-run `Ctx` from
//! that seed (a worker that only calls `with_ctx` ignores any seed entirely). This is the
//! mechanism for handing request-scoped caller data — tenant id, user id, auth subject — to the
//! worker, **without** ever serializing posture itself: posture stays worker-static (above); the
//! seed carries data, not policy.
//!
//! **Fail-fast contract.** The seeded factory slot is fallible internally: a
//! [`worker::TemporalAgentWorkerBuilder::try_with_seeded_ctx`] factory that rejects a seed maps to
//! a **non-retryable** activity failure, so a malformed or hostile seed fails the run immediately
//! rather than retry-looping forever (`render_instructions` carries no retry policy of its own) or
//! silently falling back to a default identity under the wrong caller. **Prefer
//! `try_with_seeded_ctx` over the infallible `with_seeded_ctx` whenever the seed drives
//! authorization** — `with_seeded_ctx`'s totality contract requires its closure never panic,
//! which is the wrong tool for rejecting a bad seed.
//!
//! **The seed is recorded in Temporal history.** Keep it small (ids, claims) — never bulk data,
//! and never put secrets in it. History is a permanent persistence boundary, same as tool output
//! (below).
//!
//! ## Per-run authorization without a serializable policy
//!
//! A worker-registered [`PermissionPolicy`](paigasus_helikon_core::PermissionPolicy) is a trait
//! object and stays worker-static — it is never serialized. Because the worker rebuilds `Ctx`
//! from the per-run seed before applying posture, the policy's `check(ctx, tool, args)` can read
//! `ctx.user_ctx()` (the seeded value) and make **request-scoped** decisions — e.g. "tenant `acme`
//! may run `Bash`, others may not" — giving per-run authorization from a static policy plus a
//! dynamic seed, with no policy ever crossing the wire.
//!
//! **The policy is only reachable in some modes.**
//! [`PermissionMode::Bypass`](paigasus_helikon_core::PermissionMode) allows every call before the
//! policy runs, and [`PermissionMode::DontAsk`](paigasus_helikon_core::PermissionMode) denies
//! every call the same way (both short-circuit); a seed-driven per-tenant policy is therefore only
//! consulted under `Default`, `AcceptEdits`, or `Plan`. A worker that combines `Bypass`/`DontAsk`
//! posture with a permission policy makes that policy dead code for tool calls — by design, but
//! easy to combine by accident.
//!
//! **Temporal history is a persistence boundary.** Tool outputs are redacted *before* they are
//! recorded in the workflow history (Temporal's durable storage), when `redact_output = true`
//! (the default). A worker that calls `without_output_redaction()` writes **unredacted** tool
//! output into permanent history — a posture choice made loudly, not a default.
//!
//! **The blob store of the [`claim_check`] is a second persistence boundary.** It holds the same
//! content as the history. The access rules of the namespace do not protect it, so you must
//! protect the store itself. The deletion of a workflow does not delete its blobs.
//!
//! # Retry Semantics and Tool Idempotency
//!
//! ## Model errors
//!
//! Per [ADR-10](https://smk1085.github.io/paigasus-helikon/contributing/adrs.html), the runtime
//! never retries model errors (`ModelError` variants). Model failures are **non-retryable** at the
//! activity level and cause the run to fail with [`RunError::Agent(...)`](paigasus_helikon_core::RunError)
//! carrying the provider's error message as a plain string. This differs from `TokioRunner`: the
//! typed `AgentError::Model` variant is **not** reconstructed across the durable boundary — the
//! activity failure payload carries only the message, not the original `ModelError`'s structure.
//!
//! If your application needs model retries, wrap your model in `RetryingModel` (from
//! [`paigasus_helikon_runtime_tokio`](https://docs.rs/paigasus-helikon-runtime-tokio)) before
//! registering it with the worker. That's the sanctioned retry path — retries are an
//! application-layer concern, not a runtime concern.
//!
//! ## Tool errors
//!
//! A tool-level error does not fail the activity. It returns as part of the
//! [`ToolCallOutcome`](paigasus_helikon_core::ToolCallOutcome), and the model gets it as data. The
//! model can see what went wrong and adapt. A tool panic fails the activity attempt.
//!
//! The exception is a tool error that arrives after the call was cancelled. It fails the activity
//! attempt. See [Interrupted tool calls](#crash-retry-vs-error-retry).
//!
//! ## Crash-retry vs error-retry
//!
//! The `model_retry_policy` and `tool_retry_policy` on the worker builder control **crash
//! recovery**, not application-level retries:
//!
//! - **Crash recovery**: If the activity worker crashes or times out mid-execution, Temporal
//!   retries the activity on a live worker. The workflow replays its history deterministically,
//!   returns the recorded result for activities that completed, and retries only the in-flight
//!   activity. This is the crash-resume acceptance criterion.
//! - **Application-level errors**: A model error is non-retryable at the activity level (per
//!   ADR-10). A tool error returns as an outcome. These errors do not cause a retry, except for a
//!   tool error after a cancel.
//! - **Interrupted model calls**: A model call that is cancelled before its `Finish` event is not
//!   a model error. It fails with a retryable failure of type `ModelCallInterrupted`, and Temporal
//!   runs the call again under `model_retry_policy`. The known triggers are an operator pause or
//!   reset of the activity. An activity sees these only when `heartbeat_interval` is set (see
//!   [Heartbeats](#heartbeats)).
//! - **Interrupted tool calls**: A tool call that is cancelled and then ends with an error gets a
//!   retryable failure of type `ToolCallInterrupted`. `tool_retry_policy` controls the retry. The
//!   triggers and the `heartbeat_interval` condition are the same as for a model call.
//!
//! For a model call, the following rules apply. After a pause, Temporal runs the model call again
//! when the operator unpauses the activity. This also occurs with `maximum_attempts: 1`. A pause
//! uses one attempt, so fewer attempts remain for a later crash. After a reset,
//! `maximum_attempts: 1` fails the run. To stop the retry, add `ModelCallInterrupted` to
//! [`worker::RetryPolicyConfig::non_retryable_error_types`]. Then a pause or a reset of a running
//! model call fails the run. If an operator resets attempt 2 or a later attempt, the server
//! discards its result. The heartbeat timeout then ends that attempt.
//!
//! For a tool call, the following rules apply. If the tool returns `Ok` after a cancel, the model
//! gets that result. There is one exception. If an operator resets attempt 2 or a later attempt,
//! the server discards the result, also an `Ok` result. After the heartbeat timeout, the tool runs
//! again, if the policy permits another attempt.
//!
//! A permission denial also goes to the model as usual, and it causes no retry. The activity cannot
//! find the cause of an error. Thus a real tool error that arrives after the cancel also gives a
//! `ToolCallInterrupted` failure. A retry also does the authorization again. An approval handler
//! can thus get the same question twice.
//!
//! If the policy permits more than one attempt (the default does), each pause permits one more run
//! of the tool. To stop the retry, add `ToolCallInterrupted` to
//! [`worker::RetryPolicyConfig::non_retryable_error_types`]. A cancelled call then has the same
//! result as with `maximum_attempts: 1`.
//!
//! **A blob store failure is such a case too.** With the [`claim_check`], the codec writes a tool
//! result after the tool ran. A store failure that is longer than the attempts of the codec fails
//! the activity attempt. The server then runs the tool again, if the policy permits another
//! attempt. The idempotency rule below is the same.
//!
//! **Tool idempotency under crash-retry:** A crashed tool activity runs again on a live worker.
//! Thus **tool authors must implement idempotency** if a tool call cannot safely run twice. To
//! stop a second run, set `maximum_attempts: 1` in `tool_retry_policy`. This policy applies to all
//! tools of the worker. A crash mid-tool-call then does not fail the run. The model gets a
//! `tool activity failed: …` result, and the run continues.
//!
//! With `maximum_attempts: 1`, a pause or a reset does not cause a second run. The worker adds
//! `ToolCallInterrupted` to the non-retryable types. If a cancelled call ends with an error, the
//! activity closes at once, without an unpause. The model gets `tool activity failed: the tool
//! call was cancelled and ended with an error; it can have run in part: …`.
//!
//! The server runs no timeout for a paused activity. If the worker crashes during a pause, the
//! activity stays paused. After the unpause, the timeout applies, and the usual attempt limit
//! applies. With `maximum_attempts: 1`, the activity then closes, the model gets the timeout
//! message, and the run continues.
//!
//! Some server versions (for example 1.31.2) do not start the `start_to_close` timeout again after
//! the unpause, if it expired during the pause. If the worker crashed, the activity then stays
//! open. Heartbeats usually prevent this.
//!
//! There are two exceptions to the rule that a pause does not cause a second run:
//!
//! - A tool that panics while its activity is paused can run again.
//! - A worker with an older version of this crate can schedule the call without the
//!   `ToolCallInterrupted` name. A pause can then cause a second run.
//!
//! # Heartbeats
//!
//! [`worker::TemporalAgentWorkerBuilder::heartbeat_interval`] is opt-in (off by default,
//! preserving v0 behavior byte-for-byte when unset). When set, the worker's `call_model` and
//! `invoke_tool` activities emit a liveness `record_heartbeat` on that interval (floored to 1s),
//! and the workflow sets `heartbeat_timeout = 2 × interval` on those two activities'
//! `ActivityOptions` (`render_instructions` never gets one — it is fast and does no network I/O).
//! This **speeds reclamation of a crashed worker's in-flight attempt** well below the activity's
//! full `start_to_close` bound.
//!
//! An activity sees an operator pause or reset only when heartbeats are on. Such a cancel can cause
//! a retry of a model call or a tool call (see
//! [Retry Semantics and Tool Idempotency](#retry-semantics-and-tool-idempotency)).
//!
//! Heartbeats continue after a cancel until the call ends. This is important for a tool that
//! ignores the cancel. Without these heartbeats, a reset can cause a heartbeat timeout, and the
//! server can then run the tool again.
//!
//! **Honest caveat — a starved live worker can trip the same timeout.** A `heartbeat_timeout`
//! fires whenever the ticker stops polling, which happens both when the worker crashes (the
//! intended win) *and* when a live worker's async executor is starved by a blocking/CPU-bound
//! tool `invoke` (e.g. a synchronous `std::process::Command`, or heavy compute with no `.await`).
//! In that case Temporal re-dispatches the tool call to another worker, narrowing the double-run
//! window from the activity's full `start_to_close` timeout (default 300s) down to roughly
//! `2 × interval`. **Recommendation: offload blocking or CPU-bound tool work via
//! `tokio::task::spawn_blocking`** so the executor keeps polling the heartbeat ticker. This
//! interacts directly with the **tool idempotency under crash-retry** warning above — enabling
//! heartbeats is a latency/reclamation *tuning* choice with that trade-off, not a free win.
//!
//! # Payload Budget and Conversation Size
//!
//! The durable driver builds every `ModelRequest` from the **full conversation** — including all
//! history since the run started. This means each `call_model` activity payload includes the
//! entire conversation-so-far, causing payload size to grow quadratically with the number of turns.
//!
//! ## Without the claim check
//!
//! Temporal's default gRPC payload limit is ~2–4 MB, with server-side warnings around 512 KB.
//!
//! **Practical budget for v0:** A single activity payload should stay under **~1.5 MB of JSON**.
//! This typically allows **15–20 turns** with tool outputs averaging **≤50 KB each**. A tool
//! result above the payload limit fails its activity with a retryable `PayloadsTooLarge` failure. With
//! the default retry policy, the activity then retries with no end. With a finite attempt limit,
//! the model gets a tool error.
//!
//! **Strategies to fit within the budget:**
//! - Bound tool output size via the tool implementation (e.g., truncate summaries, paginate results).
//! - Limit `max_turns` in [`RunConfig`](paigasus_helikon_core::RunConfig) to stay within the turn budget.
//! - Monitor your actual payload sizes in Temporal's Web UI to verify your use case fits.
//!
//! **The `Ctx` seed adds to this budget too.** When a client sets
//! [`runner::TemporalRunnerConfig::with_ctx_seed`], that seed is serialized into the activity
//! input on **every** `render_instructions` and `invoke_tool` call (once per turn and once per
//! tool call, not once per run) — keep it small (ids, claims), not bulk data.
//!
//! ## With the claim check
//!
//! [`claim_check`] moves a large payload to a blob store, and the history holds a small reference.
//! One payload is then no longer limited by the Temporal payload limit. The number of bytes does
//! not decrease. The claim check is opt-in. See the [`claim_check`] module for the setup, the
//! rollout and rollback steps, the blob lifetime rule and the limits.
//!
//! A replay of a workflow runs the codec again for the whole history, with one store call for each
//! offloaded payload, inside one workflow task. Use a fast store, and keep runs short enough to
//! replay within the workflow task timeout (10 s by default).
//!
//! Conversation compaction is follow-up work (SMA-1166).
//!
//! # Upgrade Discipline and Determinism
//!
//! The workflow's deterministic core is [`paigasus_helikon_core::loop_state::transition`], which
//! lives in a separately versioned crate. Replaying an in-flight workflow against a worker with a
//! **different version of `paigasus-helikon-core` or `paigasus-helikon-runtime-temporal`** can
//! cause non-determinism errors (the workflow's replayed decisions don't match the new code's
//! logic).
//!
//! **Activity input encoding is not a replay hazard.** Temporal's replay check compares an
//! activity's **id** and **type** only — never its input payloads
//! (`temporalio-sdk-core-0.9.0`, `activity_state_machine.rs`, the
//! `IdAndTypeDeterminismChecks` gate). Changing how an activity's arguments are encoded
//! therefore cannot trip the non-determinism checker; *renaming* an activity would. This
//! statement is pinned to `temporalio-* = 1.0.0` / `temporalio-sdk-core = 0.9.0` and must
//! be re-verified on any SDK bump.
//! (Re-verified for 1.0 in SMA-622: `on_activity_task_scheduled` in
//! `temporalio-sdk-core-0.9.0` is byte-identical to the 0.7.0 body and still compares only
//! `act_id`/`activity_id` and `act_type`/`activity_type`, never payloads. Activity and
//! workflow *type names* are derived unchanged as well
//! (`temporalio-macros-1.0.0/src/activities_definitions.rs:548`,
//! `workflow_definitions.rs:644-647`), so registered names are stable across the bump —
//! which is what makes this guarantee useful rather than merely true.
//! Previously re-verified for 0.7 in SMA-549.)
//!
//! **A mixed 0.7/1.0 worker fleet is not proven safe.** The two properties above are
//! established: input encoding is not a replay hazard, and activity/workflow type names
//! do not move. Beyond them, nothing in CI exercises a 1.0 worker replaying a history
//! written by a 0.7 worker — `temporal-it` starts a fresh server, so it only ever replays
//! its own 1.0 histories. Prefer draining in-flight runs across this upgrade, or use a
//! blue-green task queue, exactly as for the 0.5.0 envelope change below.
//!
//! **Live events and a mixed fleet.** The live events query adds no command to the history. But one
//! worker can answer the query, and a worker with different code can complete the run. The stream
//! of `run_streamed` can then have a duplicate or a gap. The runner logs a warning when the sent
//! events differ from the run outcome. The session never has this defect, because it gets only the
//! events of the outcome.
//!
//! **The set of registered tool names is part of the replay surface.** The deterministic core
//! decides whether a tool call is unknown by comparing its name with the registered tool names,
//! MCP tool names included. After three turns in sequence with only unknown tool calls, the run
//! fails. A worker that registers a different set of names can decide differently on replay.
//! Before you rename or remove a tool, drain the in-flight runs, or use a blue-green task queue.
//!
//! **SMA-484 wire change (activity inputs are envelope-only as of 0.3.0).** Each of
//! `render_instructions` / `call_model` / `invoke_tool` takes one self-describing JSON-object
//! payload, and that is now the **only** shape a worker decodes. The pre-envelope positional
//! shapes (0.2.1 and earlier) are recognized solely to produce a named decode error; SMA-462's
//! 0.2.2 release, which decoded both, is the migration bridge **for 0.2.0 and 0.2.1**. 0.1.x
//! remains outside the support window and fails closed as before — see the 0.1.x note below,
//! because the bridge does not rescue it.
//!
//! **Upgrading from 0.2.0 or 0.2.1 requires a stop at 0.2.2**, for activity inputs:
//!
//! | from → to | outcome |
//! |---|---|
//! | `0.2.2` → `0.3.0` | compatible **both** ways — both encode and decode the envelope; no drain needed for this change |
//! | `0.2.0` / `0.2.1` → `0.3.0`, directly | **broken both ways** — `0.3.0` cannot read legacy-queued tasks, and a `0.2.0`/`0.2.1` worker cannot read an envelope |
//! | `0.2.0` / `0.2.1` → `0.2.2` → `0.3.0` | works, **provided in-flight runs are drained while the fleet is on 0.2.2** |
//!
//! **0.1.x cannot use the bridge.** 0.2.2 decodes the 0.2.0/0.2.1 arities specifically, and only
//! `call_model`'s shape (2 payloads) happens to be unchanged since 0.1.x. A 0.1.x
//! `render_instructions` task is one payload and fails in 0.2.2's envelope arm; a 0.1.x
//! `invoke_tool` task is two payloads, which is not `invoke_tool`'s legacy arity, so it fails
//! there too. A fleet on 0.1.x must therefore drain (or terminate) its in-flight runs outright
//! rather than hopping through 0.2.2. Note the *diagnostic* wording stays "0.2.1 and earlier"
//! deliberately: it describes the shape that arrived, and `call_model`'s 2-payload shape really
//! does date back to 0.1.x.
//!
//! Throughout this section, *drain* means: stop starting new executions on the task queue, and
//! wait until every execution already on it reaches a **terminal** state — not merely pausing
//! new runs.
//!
//! **If a 0.3.0 worker meets a pre-envelope task anyway**, it logs at `ERROR` and fails the
//! attempt **retryably**, so Temporal re-dispatches. That is the recovery path: any worker on
//! 0.2.2 still polling the queue decodes and executes the task, for as long as 0.2.2 can still
//! decode the nested core types in play (see the field-evolution scope below). Re-join one, let
//! in-flight runs drain, then remove it. 0.2.2 and 0.3.0 share identical workflow logic, so a
//! temporary mixed fleet across this pair is not a replay hazard; the one-version-at-a-time rule
//! above still governs every other pair. A run that cannot be drained in an acceptable window is
//! handled with a blue-green task queue (below) or by terminating the execution.
//!
//! **The envelope is unreadable below 0.2.2, and that matters during a rolling deploy.** A
//! **0.2.1-and-earlier** worker handed an envelope payload cannot decode it. It fails the
//! attempt retryably and Temporal re-dispatches until a worker that understands the envelope
//! takes it. The same is true of a 0.3.0 worker handed a pre-envelope payload. Four things bound
//! that recovery:
//!
//! 1. A finite `maximum_attempts` on `model_retry_policy` / `tool_retry_policy` can be exhausted.
//! 2. `WorkflowInput::timeout_ms` interrupts the whole run on its own schedule, regardless of
//!    retry policy.
//! 3. A terminal `render_instructions` failure ends the run; it is not a degraded step.
//! 4. Exhausted `invoke_tool` retries are folded into a tool-error result and fed to the model
//!    rather than failing loudly.
//!
//! **Neither of the first two is on by default.** `render_instructions` is built with no retry
//! policy at all, so the Temporal server default — unlimited attempts — applies; and
//! `WorkflowInput::timeout_ms` is `None` unless set, meaning no deadline. On a default
//! configuration the retry loop is therefore **unbounded**: the run retries indefinitely, writing
//! one `ActivityTaskFailed` event per attempt and consuming workflow history. Do not rely on the
//! failure self-terminating; recovery is operator action.
//!
//! So: **keep the mixed-fleet window short**, and either drain in-flight runs first or ensure
//! retry caps are unlimited and run deadlines generous for the duration of the rollout.
//!
//! **Rolling back.** Once a worker has queued an envelope-shaped activity task, that payload is
//! frozen in the `ActivityTaskScheduled` event and every retry re-delivers it. A rollback to
//! **below 0.2.2** leaves those activities undecodable until the run deadline — which, on a
//! default configuration, does not exist. **Drain in-flight runs before rolling back below 0.2.2.**
//! Rolling back from 0.3.0 to 0.2.2 is safe: 0.2.2 decodes the envelope.
//!
//! **What this buys.** Future additive changes to an activity's input are compatible in both
//! directions, because the envelope is self-describing: unknown fields are ignored and absent
//! fields default. That guarantee is scoped to **the envelope's own field set**. It does *not*
//! extend to the `paigasus-helikon-core` types nested inside those envelopes (`ModelRequest`,
//! `ToolCallRequest`), nor to activity **outputs** — a serde change in any of those breaks the
//! wire exactly as before.
//!
//! **Operational guidance:**
//!
//! 1. **Upgrade one release at a time.** Skipping a release skips the overlap window in which
//!    both shapes are readable (a fleet on 0.2.0 or 0.2.1 goes → 0.2.2 → 0.3.0, draining while
//!    on 0.2.2; 0.1.x has no such overlap and must drain outright).
//! 2. **Drain in-flight runs before redeploying** when in doubt. Agent runs are typically
//!    minutes-to-hours, not months. Alternatively use blue-green task queues: point the old
//!    worker to `"queue-v1"` and the runner to `"queue-v2"`, run new workflows on v2 while old
//!    ones drain from v1, then decommission v1.
//! 3. **Check the CHANGELOG.** Any release whose transition behavior changed is flagged as
//!    replay-breaking.
//! 4. **Production path:** [Temporal Worker Versioning (Build IDs)](https://docs.temporal.io/workers#worker-versioning)
//!    is the long-term solution for zero-downtime updates; support is pending in the Rust SDK.
//!
//! # Links
//!
//! - [API reference (docs.rs)](https://docs.rs/paigasus-helikon-runtime-temporal)
//! - [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [Runtimes](https://smk1085.github.io/paigasus-helikon/concepts/runtimes.html)
//! - [Temporal documentation](https://docs.temporal.io)
//! - [Source & issues](https://github.com/SMK1085/paigasus-helikon)

/// Thin Temporal activity layer over the SDK-free driver-facing inner
/// functions, plus the process-local per-agent registry a durable worker
/// resolves by name (never serialized — see [`driver::AgentPlan`]'s docs on
/// why). Private: every externally-relevant type it defines is re-exported
/// or consumed through [`worker`].
mod activities;
/// Wire codec for activity inputs: one self-describing envelope payload per
/// activity. The pre-envelope positional shapes (0.2.1 and earlier) are
/// recognized only to produce a named decode error. Private — the envelope
/// types never cross the public API boundary.
mod activity_input;
/// The claim check: large Temporal payloads go to a blob store.
pub mod claim_check;
/// The pure durable-loop step machine.
///
/// [`driver::DurableDriver`] wraps [`paigasus_helikon_core::transition`] with
/// the bookkeeping (conversation, accumulated events, cumulative usage) a
/// Temporal workflow needs to drive an agent run one activity result at a
/// time, without any Temporal SDK dependency of its own.
pub mod driver;
/// Error types for the Temporal-backed durable runtime.
pub mod error;
/// The client-side wait for a run: result, cancel request and live polls.
mod live;
/// The wait for the result of a run, with recovery after a server outage.
mod outage;
/// Wire-format payload types exchanged between the Temporal workflow and its
/// activities.
pub mod payloads;
/// The client-side [`paigasus_helikon_core::Runner`] implementation:
/// [`runner::TemporalRunner`] starts the durable workflow, awaits its outcome
/// (with cooperative cancellation), and mirrors `TokioRunner`'s session
/// semantics at the run boundary.
pub mod runner;
/// Temporal worker construction: builds a [`worker::TemporalAgentWorker`]
/// that serves one or more registered [`paigasus_helikon_core::LlmAgent`]s'
/// activities on a task queue.
pub mod worker;
/// The durable agent-loop workflow driven by a
/// [`crate::worker::TemporalAgentWorker`]. Internal: the public entry points
/// are [`worker::TemporalAgentWorker`] (worker side) and
/// [`runner::TemporalRunner`] (client side).
mod workflow;
