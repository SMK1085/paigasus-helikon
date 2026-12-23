//! Thin Temporal activity layer over the SDK-free `*_inner` functions.
//!
//! [`call_model_inner`], [`invoke_tool_inner`], and [`render_instructions_inner`]
//! are unit-testable without a Temporal worker: they take a [`DurableAgentDef`]
//! (or its parts) directly and contain no `temporalio-*` types. The
//! `#[temporalio_macros::activities]` impl block at the bottom of this file is
//! the thin Temporal-facing wrapper Task 8's workflow calls via
//! `WorkflowContext::execute_activity`.
//!
//! # Why the wrapper is `Ctx`-erased
//!
//! `temporalio_macros::activities` copies the annotated impl block's `Self`
//! type verbatim into fresh, non-generic `ActivityDefinition`/
//! `ActivityImplementer` impls — confirmed by reading
//! `temporalio-macros-1.0.0/src/activities_definitions.rs`: its codegen never
//! threads `self.impl_block.generics` into the generated code. A literal
//! `impl<Ctx> AgentActivities<Ctx> { #[activities] ... }` therefore does not
//! compile (`Ctx` is unbound in the generated impls). [`DurableAgentRuntime`]
//! erases `Ctx` behind a trait object so the `#[activities]` impl block
//! itself (on [`AgentActivities`]) can stay non-generic; [`TypedRuntime`] is
//! the concrete, `Ctx`-generic implementer built by
//! [`crate::worker::TemporalAgentWorkerBuilder::build`].

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use paigasus_helikon_core::{
    execute_tool_call, CancellationToken, Instructions, Model, ModelRequest, ModelTurnAccumulator,
    RunContext, Tool, ToolCallOutcome, ToolCallRequest,
};
use temporalio_common::error::ApplicationErrorCategory;
use temporalio_sdk::activities::{ActivityContext, ActivityError};
use temporalio_sdk::ApplicationFailure;

use crate::activity_input::{
    CallModelArgs, CallModelInput, InvokeToolArgs, InvokeToolInput, RenderInstructionsArgs,
    RenderInstructionsInput,
};
use crate::driver::AgentPlan;
use crate::error::ErrorKindPayload;
use crate::payloads::ModelTurnResult;

/// Static per-agent definition snapshot a Temporal worker plans and executes
/// against.
///
/// Built once per agent by
/// [`crate::worker::TemporalAgentWorkerBuilder::register`] and looked up by
/// name from the worker's process-local registry — **never serialized**.
/// `plan`'s `output` field (an `OutputType`) carries a `#[serde(skip)]`
/// validator that fails closed after any deserialize round-trip (SMA-332
/// Task 6), so `DurableAgentDef` must stay in-process for the lifetime of
/// the worker rather than crossing any wire boundary.
pub(crate) struct DurableAgentDef<Ctx> {
    /// Agent name — the registry key and the [`ModelTurnAccumulator`]
    /// attribution for reassembled turns.
    pub name: String,
    /// System-prompt renderer.
    pub instructions: Arc<dyn Instructions<Ctx>>,
    /// The model this agent calls each turn.
    pub model: Arc<dyn Model>,
    /// Tools available to this agent.
    pub tools: Vec<Arc<dyn Tool<Ctx>>>,
    /// Snapshot of tool/model/output configuration the durable driver plans
    /// against.
    ///
    /// Written by [`crate::worker::TemporalAgentWorkerBuilder::register`] and
    /// read by [`crate::worker::TemporalAgentWorkerBuilder::build`], which
    /// clones it (`def.plan.clone()`) into the `Ctx`-free `AgentPlan` map the
    /// durable workflow plans against via `DurableDriver::new`.
    pub plan: AgentPlan,
}

/// The application failure type of an interrupted model call.
///
/// A user can put this name in
/// `RetryPolicyConfig::non_retryable_error_types`. Do not change it.
const MODEL_CALL_INTERRUPTED_TYPE: &str = "ModelCallInterrupted";

/// The application failure type of an interrupted tool call.
///
/// A user can put this name in
/// `RetryPolicyConfig::non_retryable_error_types`. Do not change it.
pub(crate) const TOOL_CALL_INTERRUPTED_TYPE: &str = "ToolCallInterrupted";

/// A tool call that was cancelled and ended with an error.
#[derive(Debug)]
pub(crate) struct ToolCallInterrupted {
    /// The text of the tool error.
    pub(crate) error: String,
}

/// Why [`call_model_inner`] gave no turn.
#[derive(Debug)]
pub(crate) enum CallModelError {
    /// The token fired before the turn gave `Finish`.
    Interrupted,
    /// The model call or the turn failed.
    Failed(ErrorKindPayload),
}

/// Invoke `model`, draining its event stream into one aggregated
/// [`ModelTurnResult`].
///
/// SDK-free: unit-testable without a Temporal worker.
///
/// If `cancel` fired before the turn gave `Finish`, the result is
/// [`CallModelError::Interrupted`]. This applies to an error from
/// [`Model::invoke`], to a stream-level error and to the end of the stream. A
/// stream ends with no `Finish` and no error after a cancel, so the turn can be
/// cut.
///
/// All other failures are [`CallModelError::Failed`]. A
/// [`paigasus_helikon_core::ModelError`] degrades to
/// [`ErrorKindPayload::Model`]. A drained stream that fails to reassemble
/// (invalid tool-call-argument JSON, or parallel tool calls under a blank
/// `call_id`) degrades to [`ErrorKindPayload::Other`].
///
/// The activity does not report `ActivityError::Cancelled` for an interrupted
/// call. The server refuses it when nobody asked for a cancel, as for an
/// operator pause or reset. The SDK also hides the reason of the cancel.
pub(crate) async fn call_model_inner(
    model: &dyn Model,
    agent_name: &str,
    request: ModelRequest,
    cancel: CancellationToken,
) -> Result<ModelTurnResult, CallModelError> {
    use futures_util::StreamExt;

    let mut acc = ModelTurnAccumulator::new(agent_name);
    // A model error is a cut turn if the token fired before `Finish`.
    let model_error = |message: String, finish_seen: bool| {
        if cancel.is_cancelled() && !finish_seen {
            // The result does not carry the text of the error. Keep it here.
            tracing::debug!(
                target: "paigasus::runtime_temporal::activities",
                error = %message,
                "model error after a cancel; reporting the call as interrupted",
            );
            CallModelError::Interrupted
        } else {
            CallModelError::Failed(ErrorKindPayload::Model { message })
        }
    };

    let mut stream = model
        .invoke(request, cancel.clone())
        .await
        .map_err(|e| model_error(e.to_string(), false))?;

    while let Some(event) = stream.next().await {
        match event {
            Ok(ev) => acc.observe(&ev),
            Err(e) => return Err(model_error(e.to_string(), acc.finish_seen())),
        }
    }

    // Check before `finish()`: a cut turn can have incomplete tool arguments.
    if cancel.is_cancelled() && !acc.finish_seen() {
        return Err(CallModelError::Interrupted);
    }

    acc.finish()
        .map(ModelTurnResult)
        .map_err(|message| CallModelError::Failed(ErrorKindPayload::Other { message }))
}

/// Execute one tool call through the shared authorize -> invoke -> redact
/// pipeline ([`execute_tool_call`]) and classify its result.
///
/// SDK-free.
///
/// | Result of the call | Run token fired | Return value |
/// |---|---|---|
/// | `Ok` | any | the outcome |
/// | error | no | the outcome |
/// | permission denied | any | the outcome |
/// | other error | yes | [`ToolCallInterrupted`] |
///
/// The run token is `run_ctx.cancel()`. The tool gets a child of this token,
/// and a tool can cancel its child itself. Thus the function does not read the
/// child.
///
/// A denial counts also after a cancel. The tool did not run, so the outcome
/// tells the model nothing false. A permission policy can see the cancel and
/// deny because of it, and this is also safe.
///
/// An unknown tool name or a failed call is folded into `outcome.result`'s
/// `Err` string per [`execute_tool_call`]'s contract. The
/// `AgentEvent::PermissionDenied` event identifies a denial and is then
/// dropped: v0's durable event log (`DurableRunOutcome::events`) does not carry
/// per-tool permission events, and the denial reason is already in the
/// outcome's `Err` string.
pub(crate) async fn invoke_tool_inner<Ctx: Send + Sync + 'static>(
    def: &DurableAgentDef<Ctx>,
    run_ctx: &RunContext<Ctx>,
    call: ToolCallRequest,
) -> Result<ToolCallOutcome, ToolCallInterrupted> {
    let tool_ctx = run_ctx.to_tool_context();
    let (outcome, denial) = execute_tool_call(&def.tools, run_ctx, &tool_ctx, &call).await;
    match &outcome.result {
        Err(error) if denial.is_none() && run_ctx.cancel().is_cancelled() => {
            Err(ToolCallInterrupted {
                error: error.clone(),
            })
        }
        _ => Ok(outcome),
    }
}

/// Render this agent's system-prompt text for `run_ctx`.
///
/// SDK-free.
pub(crate) async fn render_instructions_inner<Ctx: Send + Sync + 'static>(
    def: &DurableAgentDef<Ctx>,
    run_ctx: &RunContext<Ctx>,
) -> String {
    def.instructions.render(run_ctx)
}

// ---------------------------------------------------------------------------
// Temporal activity layer (Step 4): thin, Ctx-erased wrapper over the inner
// functions above.
// ---------------------------------------------------------------------------

/// `Ctx`-erased seam behind the (necessarily non-generic) `#[activities]`
/// impl block on [`AgentActivities`]. See the module docs for why this
/// erasure is required.
#[async_trait]
trait DurableAgentRuntime: Send + Sync {
    /// See [`render_instructions_inner`].
    async fn render_instructions(
        &self,
        agent_name: &str,
        ctx_seed: Option<serde_json::Value>,
        cancel: CancellationToken,
    ) -> Result<String, ActivityError>;
    /// See [`call_model_inner`].
    async fn call_model(
        &self,
        agent_name: &str,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelTurnResult, ActivityError>;
    /// See [`invoke_tool_inner`].
    async fn invoke_tool(
        &self,
        agent_name: &str,
        call: ToolCallRequest,
        ctx_seed: Option<serde_json::Value>,
        cancel: CancellationToken,
    ) -> Result<ToolCallOutcome, ActivityError>;
}

/// The `Ctx`-generic [`DurableAgentRuntime`] implementer: the process-local
/// registry of every agent this worker was built with, plus the per-run
/// `Ctx` factory.
struct TypedRuntime<Ctx: Send + Sync + 'static> {
    registry: Arc<HashMap<String, Arc<DurableAgentDef<Ctx>>>>,
    ctx_factory: crate::worker::CtxFactory<Ctx>,
    posture: crate::worker::WorkerPosture<Ctx>,
}

impl<Ctx: Send + Sync + 'static> TypedRuntime<Ctx> {
    /// Look up the named agent, or a non-retryable [`ActivityError`] if no
    /// such agent is registered on this worker (a configuration error, not
    /// a transient one — retrying can't fix it).
    fn resolve(&self, agent_name: &str) -> Result<Arc<DurableAgentDef<Ctx>>, ActivityError> {
        self.registry.get(agent_name).cloned().ok_or_else(|| {
            ActivityError::application(ApplicationFailure::non_retryable(format!(
                "no agent named '{agent_name}' is registered on this worker"
            )))
        })
    }

    /// A fresh ephemeral [`RunContext`] (in-memory session, no hooks) for one
    /// activity invocation, built from `seed` and wired to `cancel`.
    ///
    /// A seed the `ctx_factory` rejects becomes a **non-retryable**
    /// [`ActivityError`] (the BLOCKER fix: a hostile/malformed seed must fail
    /// the run fast rather than retry-looping forever).
    fn run_context(
        &self,
        seed: Option<serde_json::Value>,
        cancel: CancellationToken,
    ) -> Result<RunContext<Ctx>, ActivityError> {
        let user_ctx = (self.ctx_factory)(seed).map_err(|e| {
            ActivityError::application(ApplicationFailure::non_retryable(format!(
                "ctx seed rejected: {e}"
            )))
        })?;
        let ctx = RunContext::ephemeral(user_ctx).with_cancel(cancel);
        Ok(self.posture.apply(ctx))
    }
}

#[async_trait]
impl<Ctx: Send + Sync + 'static> DurableAgentRuntime for TypedRuntime<Ctx> {
    async fn render_instructions(
        &self,
        agent_name: &str,
        ctx_seed: Option<serde_json::Value>,
        cancel: CancellationToken,
    ) -> Result<String, ActivityError> {
        let def = self.resolve(agent_name)?;
        let run_ctx = self.run_context(ctx_seed, cancel)?;
        Ok(render_instructions_inner(&def, &run_ctx).await)
    }

    async fn call_model(
        &self,
        agent_name: &str,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ModelTurnResult, ActivityError> {
        let def = self.resolve(agent_name)?;
        call_model_inner(def.model.as_ref(), &def.name, request, cancel)
            .await
            .map_err(call_model_error_to_activity_error)
    }

    async fn invoke_tool(
        &self,
        agent_name: &str,
        call: ToolCallRequest,
        ctx_seed: Option<serde_json::Value>,
        cancel: CancellationToken,
    ) -> Result<ToolCallOutcome, ActivityError> {
        let def = self.resolve(agent_name)?;
        let run_ctx = self.run_context(ctx_seed, cancel)?;
        invoke_tool_inner(&def, &run_ctx, call)
            .await
            .map_err(tool_call_interrupted_to_activity_error)
    }
}

/// Fold a non-retryable [`ErrorKindPayload`] into an [`ActivityError`],
/// carrying `serde_json::to_string(&kind)` as the failure's message/details
/// per ADR-10 (no silent auto-retry inside the loop) — a model failure the
/// workflow's `DurableDriver` should observe as terminal, not something
/// Temporal's own activity-retry machinery should mask by retrying
/// transparently.
fn error_kind_to_activity_error(kind: ErrorKindPayload) -> ActivityError {
    let json = serde_json::to_string(&kind).unwrap_or_else(|e| {
        format!(r#"{{"Other":{{"message":"failed to serialize ErrorKindPayload: {e}"}}}}"#)
    });
    ActivityError::application(ApplicationFailure::non_retryable(json))
}

/// Map a [`CallModelError`] to the failure of the `call_model` activity.
///
/// An interrupted call is an infrastructure event, not a model error, so the
/// failure is retryable. Its category is `Benign`, so an operator action does
/// not count in the activity-failure metric.
fn call_model_error_to_activity_error(e: CallModelError) -> ActivityError {
    match e {
        CallModelError::Failed(kind) => error_kind_to_activity_error(kind),
        CallModelError::Interrupted => {
            tracing::info!(
                target: "paigasus::runtime_temporal::activities",
                "model call cancelled before the turn was complete; reporting a retryable failure",
            );
            ActivityError::application(
                ApplicationFailure::builder(
                    "the model call was cancelled before the turn was complete",
                )
                .type_name(MODEL_CALL_INTERRUPTED_TYPE.to_owned())
                .category(ApplicationErrorCategory::Benign)
                .build(),
            )
        }
    }
}

/// Map a [`ToolCallInterrupted`] to the failure of the `invoke_tool` activity.
///
/// The failure is retryable, and the retry policy of the activity decides if
/// the tool runs again. Its category is `Benign`, as for the model call. The
/// message contains the tool error, because the model gets the message if no
/// retry occurs.
fn tool_call_interrupted_to_activity_error(e: ToolCallInterrupted) -> ActivityError {
    tracing::info!(
        target: "paigasus::runtime_temporal::activities",
        "tool call cancelled and ended with an error; reporting a retryable failure",
    );
    tracing::debug!(
        target: "paigasus::runtime_temporal::activities",
        error = %e.error,
        "tool error after a cancel",
    );
    ActivityError::application(
        ApplicationFailure::builder(anyhow::anyhow!(
            "the tool call was cancelled and ended with an error; it can have run in part: {}",
            e.error
        ))
        .type_name(TOOL_CALL_INTERRUPTED_TYPE.to_owned())
        .category(ApplicationErrorCategory::Benign)
        .build(),
    )
}

/// Generic cancellation/heartbeat race, decoupled from `ActivityContext` so it
/// is unit-testable. Polls `work` and `cancelled` before the heartbeat tick
/// (`biased`). On cancellation it runs `on_cancel` once, then **awaits `work`
/// to completion** (never drops it — no detached task leak). When
/// `heartbeat_interval` is `Some`, `on_heartbeat` fires each tick until `work`
/// completes, also after a cancel. Without these heartbeats, `work` that ends
/// slowly can get a false heartbeat timeout. When an attempt reaches the
/// `start_to_close` timeout of the activity, the server ends that attempt. This
/// does not stop `work` on the worker.
///
/// `on_heartbeat` returns a future because temporalio 0.7 made
/// `ActivityContext::record_heartbeat` async (it performs payload conversion).
/// It is awaited inside the tick arm rather than spawned, so a slow heartbeat
/// delays the next tick instead of leaking a detached task.
///
/// Deliberately `FnMut() -> Hb` with a concrete `Hb`, NOT `AsyncFnMut`. The
/// latter desugars to a higher-ranked bound, and the `#[activities]` macro then
/// fails with "implementation of `Send` is not general enough" — rustc cannot
/// prove `&ActivityContext: Send` for *any* lifetime even though it holds for
/// each concrete one. A single concrete `Hb` sidesteps the higher-ranked
/// bound entirely; the returned future borrows the context from the enclosing
/// scope, which outlives every call.
async fn race_loop<T, Hb>(
    work: impl std::future::Future<Output = T>,
    cancelled: impl std::future::Future<Output = ()>,
    on_cancel: impl FnOnce(),
    heartbeat_interval: Option<Duration>,
    mut on_heartbeat: impl FnMut() -> Hb,
) -> T
where
    Hb: std::future::Future<Output = ()>,
{
    tokio::pin!(work, cancelled);
    let mut ticker = heartbeat_interval.map(tokio::time::interval);
    let mut on_cancel = Some(on_cancel);
    loop {
        tokio::select! {
            biased;
            result = &mut work => return result,
            // The guard disables this branch after the first cancel. A future
            // must not be polled again after it is complete. The loop continues,
            // so the heartbeats continue and `work` is not dropped.
            () = &mut cancelled, if on_cancel.is_some() => {
                if let Some(on_cancel) = on_cancel.take() {
                    on_cancel();
                }
            }
            _ = async {
                match ticker.as_mut() {
                    Some(t) => { t.tick().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                on_heartbeat().await;
            }
        }
    }
}

/// Race `work` against the activity's cancellation signal, emitting liveness
/// heartbeats every `heartbeat` while it runs (when configured).
///
/// If the activity is cancelled first, propagate that into `cancel` (so the
/// in-flight [`Model`]/[`Tool`] call can wind down per its own cancellation
/// contract) and then await `work` to completion, so callers still get a
/// coherent result instead of a dropped future — and so this never leaks a
/// detached task waiting on a cancellation signal that may never fire.
/// Heartbeats continue during this wait. When an attempt reaches the
/// `start_to_close` timeout of the activity, the server ends that attempt. This
/// does not stop `work` on the worker.
async fn race_with_activity_cancellation<T>(
    activity_ctx: &ActivityContext,
    cancel: CancellationToken,
    heartbeat: Option<Duration>,
    work: impl std::future::Future<Output = T>,
) -> T {
    race_loop(
        work,
        activity_ctx.cancelled(),
        || cancel.cancel(),
        heartbeat,
        // 1.0: `record_heartbeat` is async and fallible (payload conversion).
        // A heartbeat is best-effort liveness signalling — a conversion failure
        // on an empty payload is not actionable and must not abort the work.
        || async {
            if let Err(e) = activity_ctx.record_heartbeat(Vec::<u8>::new()).await {
                tracing::debug!(
                    target: "paigasus::runtime_temporal::activities",
                    error = %e,
                    "record_heartbeat failed; continuing",
                );
            }
        },
    )
    .await
}

/// The `Ctx`-erased, non-generic activities struct registered on the
/// worker's task queue. See the module docs for why it holds a trait object
/// rather than a `Ctx`-generic field directly.
pub(crate) struct AgentActivities {
    runtime: Arc<dyn DurableAgentRuntime>,
    /// Liveness heartbeat interval for the `call_model`/`invoke_tool`
    /// activities (`None` disables heartbeating). Set via
    /// [`crate::worker::TemporalAgentWorkerBuilder::heartbeat_interval`].
    heartbeat_interval: Option<Duration>,
}

/// Build the [`AgentActivities`] instance a [`crate::worker::TemporalAgentWorker`]
/// registers for its task queue, from a `Ctx`-generic registry + ctx
/// factory. This is the erasure boundary: past this call, `Ctx` no longer
/// appears in any type the Temporal SDK holds onto.
pub(crate) fn build_activities<Ctx: Send + Sync + 'static>(
    registry: Arc<HashMap<String, Arc<DurableAgentDef<Ctx>>>>,
    ctx_factory: crate::worker::CtxFactory<Ctx>,
    posture: crate::worker::WorkerPosture<Ctx>,
    heartbeat_interval: Option<Duration>,
) -> AgentActivities {
    AgentActivities {
        runtime: Arc::new(TypedRuntime {
            registry,
            ctx_factory,
            posture,
        }),
        heartbeat_interval,
    }
}

#[temporalio_macros::activities]
impl AgentActivities {
    /// Render the named agent's system-prompt text.
    ///
    /// `pub(crate)` so `#[activities]` emits a `pub(crate)` associated const
    /// (`AgentActivities::render_instructions`) — the typed activity marker
    /// SMA-332 Task 8's workflow passes to `WorkflowContext::execute_activity`
    /// from the sibling `workflow` module.
    #[activity]
    pub(crate) async fn render_instructions(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: RenderInstructionsInput,
    ) -> Result<String, ActivityError> {
        let RenderInstructionsArgs {
            agent_name,
            ctx_seed,
        } = input.0;
        let cancel = CancellationToken::new();
        race_with_activity_cancellation(
            &ctx,
            cancel.clone(),
            None,
            self.runtime
                .render_instructions(&agent_name, ctx_seed, cancel),
        )
        .await
    }

    /// Invoke the named agent's model for one turn.
    ///
    /// `pub(crate)` for the same marker-visibility reason as
    /// [`AgentActivities::render_instructions`].
    #[activity]
    pub(crate) async fn call_model(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: CallModelInput,
    ) -> Result<ModelTurnResult, ActivityError> {
        let CallModelArgs {
            agent_name,
            request,
        } = input.0;
        let cancel = CancellationToken::new();
        race_with_activity_cancellation(
            &ctx,
            cancel.clone(),
            self.heartbeat_interval,
            self.runtime.call_model(&agent_name, request, cancel),
        )
        .await
    }

    /// Execute one tool call for the named agent.
    ///
    /// `pub(crate)` for the same marker-visibility reason as
    /// [`AgentActivities::render_instructions`].
    #[activity]
    pub(crate) async fn invoke_tool(
        self: Arc<Self>,
        ctx: ActivityContext,
        input: InvokeToolInput,
    ) -> Result<ToolCallOutcome, ActivityError> {
        let InvokeToolArgs {
            agent_name,
            call,
            ctx_seed,
        } = input.0;
        let cancel = CancellationToken::new();
        race_with_activity_cancellation(
            &ctx,
            cancel.clone(),
            self.heartbeat_interval,
            self.runtime
                .invoke_tool(&agent_name, call, ctx_seed, cancel),
        )
        .await
    }
}

#[cfg(test)]
mod activity_marker_tests {
    use super::AgentActivities;

    /// `#[activities]` generates one associated const per `#[activity]`
    /// method (e.g. `AgentActivities::call_model`) as the typed marker
    /// `crate::workflow::DurableAgentWorkflow`'s `run_effects` passes to
    /// `WorkflowContext::execute_activity`. This test doubles as a
    /// compile-time check that the marker names match what this module's
    /// docs promise.
    #[test]
    fn activity_markers_exist_with_expected_names() {
        let _ = AgentActivities::render_instructions;
        let _ = AgentActivities::call_model;
        let _ = AgentActivities::invoke_tool;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_core::stream::BoxStream;
    use paigasus_helikon_core::{
        ContentPart, FinishReason, Item, ModelCapabilities, ModelError, ModelEvent, ModelSettings,
        ToolContext, ToolError, ToolOutput,
    };
    use serde_json::json;
    use std::sync::Mutex;
    use std::sync::OnceLock;

    // ---- error_kind_to_activity_error (ADR-10) ------------------------

    /// ADR-10: a model failure must be a **non-retryable** application error
    /// so Temporal's activity-retry machinery does not silently mask it — the
    /// workflow's `DurableDriver` must observe it as terminal. This is the
    /// embodiment of "the runner never retries model errors".
    #[test]
    fn error_kind_to_activity_error_model_is_non_retryable() {
        let err = error_kind_to_activity_error(ErrorKindPayload::Model {
            message: "connection lost".to_owned(),
        });
        match err {
            ActivityError::Application(app) => {
                assert!(
                    app.is_non_retryable(),
                    "ADR-10: model-failure activity errors must be non-retryable"
                );
            }
            other => panic!("expected ActivityError::Application, got {other:?}"),
        }
    }

    // ---- call_model_inner ---------------------------------------------

    struct ScriptedModel {
        events: Mutex<Option<Vec<Result<ModelEvent, ModelError>>>>,
    }

    impl ScriptedModel {
        fn new(events: Vec<Result<ModelEvent, ModelError>>) -> Self {
            Self {
                events: Mutex::new(Some(events)),
            }
        }
    }

    #[async_trait::async_trait]
    impl Model for ScriptedModel {
        async fn invoke(
            &self,
            _request: ModelRequest,
            _cancel: CancellationToken,
        ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
            let events = self.events.lock().unwrap().take().unwrap_or_default();
            Ok(Box::pin(futures_util::stream::iter(events)))
        }

        fn capabilities(&self) -> ModelCapabilities {
            ModelCapabilities::default()
        }
    }

    struct InvokeErrorModel;

    #[async_trait::async_trait]
    impl Model for InvokeErrorModel {
        async fn invoke(
            &self,
            _request: ModelRequest,
            _cancel: CancellationToken,
        ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
            Err(ModelError::Unavailable)
        }

        fn capabilities(&self) -> ModelCapabilities {
            ModelCapabilities::default()
        }
    }

    #[tokio::test]
    async fn call_model_inner_aggregates_happy_path() {
        let model = ScriptedModel::new(vec![
            Ok(ModelEvent::TokenDelta { text: "hel".into() }),
            Ok(ModelEvent::TokenDelta { text: "lo".into() }),
            Ok(ModelEvent::Usage {
                input_tokens: 3,
                output_tokens: 2,
                cached_input_tokens: None,
                cache_creation_input_tokens: None,
                reasoning_tokens: None,
            }),
            Ok(ModelEvent::Finish {
                reason: FinishReason::Stop,
            }),
        ]);

        let result = call_model_inner(
            &model,
            "agent-1",
            ModelRequest::new(),
            CancellationToken::new(),
        )
        .await
        .expect("happy path succeeds");

        assert_eq!(result.0.items.len(), 1);
        match &result.0.items[0] {
            Item::AssistantMessage { content, agent } => {
                assert_eq!(agent.as_deref(), Some("agent-1"));
                match &content[0] {
                    ContentPart::Text { text } => assert_eq!(text, "hello"),
                    other => panic!("expected Text, got {other:?}"),
                }
            }
            other => panic!("expected AssistantMessage, got {other:?}"),
        }
        assert_eq!(result.0.usage.input_tokens, 3);
        assert_eq!(result.0.usage.output_tokens, 2);
        assert_eq!(result.0.finish_reason, FinishReason::Stop);
    }

    #[tokio::test]
    async fn call_model_inner_invoke_error_maps_to_model_payload() {
        let model = InvokeErrorModel;
        let err = call_model_inner(
            &model,
            "agent-1",
            ModelRequest::new(),
            CancellationToken::new(),
        )
        .await
        .expect_err("invoke() error must surface as Err");
        assert!(
            matches!(err, CallModelError::Failed(ErrorKindPayload::Model { .. })),
            "expected ErrorKindPayload::Model, got {err:?}"
        );
    }

    #[tokio::test]
    async fn call_model_inner_stream_error_maps_to_model_payload() {
        let model = ScriptedModel::new(vec![Err(ModelError::Transport("boom".to_owned()))]);
        let err = call_model_inner(
            &model,
            "agent-1",
            ModelRequest::new(),
            CancellationToken::new(),
        )
        .await
        .expect_err("a stream-level Err event must surface as Err");
        match err {
            CallModelError::Failed(ErrorKindPayload::Model { message }) => {
                assert!(message.contains("boom"))
            }
            other => panic!("expected ErrorKindPayload::Model, got {other:?}"),
        }
    }

    /// Run `call_model_inner` with a token that fired before the call.
    async fn call_model_inner_cancelled(
        events: Vec<Result<ModelEvent, ModelError>>,
    ) -> CallModelError {
        let cancel = CancellationToken::new();
        cancel.cancel();
        call_model_inner(
            &ScriptedModel::new(events),
            "agent-1",
            ModelRequest::new(),
            cancel,
        )
        .await
        .expect_err("a cut turn must not be a success")
    }

    #[tokio::test]
    async fn call_model_inner_cancel_with_no_items_is_interrupted() {
        let err = call_model_inner_cancelled(vec![]).await;
        assert!(matches!(err, CallModelError::Interrupted), "got {err:?}");
    }

    #[tokio::test]
    async fn call_model_inner_cancel_with_some_items_is_interrupted() {
        let err = call_model_inner_cancelled(vec![Ok(ModelEvent::TokenDelta {
            text: "cut ".into(),
        })])
        .await;
        assert!(matches!(err, CallModelError::Interrupted), "got {err:?}");
    }

    // ---- TypedRuntime::call_model and a cancel (SMA-1020) --------------

    /// One step of a [`CutModel`] stream.
    enum Step {
        /// Give this event.
        Event(ModelEvent),
        /// Fire the cancellation token of the call.
        Cancel,
        /// Give this error.
        Fail(ModelError),
    }

    /// A model that runs a script and fires the token at a set point.
    struct CutModel {
        steps: Mutex<Vec<Step>>,
        /// When set, `invoke` runs the `Cancel` steps and returns this error.
        invoke_error: Mutex<Option<ModelError>>,
    }

    impl CutModel {
        fn new(steps: Vec<Step>) -> Self {
            Self {
                steps: Mutex::new(steps),
                invoke_error: Mutex::new(None),
            }
        }
    }

    #[async_trait::async_trait]
    impl Model for CutModel {
        async fn invoke(
            &self,
            _request: ModelRequest,
            cancel: CancellationToken,
        ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
            use futures_util::StreamExt;

            let steps = std::mem::take(&mut *self.steps.lock().unwrap());
            if let Some(error) = self.invoke_error.lock().unwrap().take() {
                if steps.iter().any(|step| matches!(step, Step::Cancel)) {
                    cancel.cancel();
                }
                return Err(error);
            }
            // The stream is lazy. A `Cancel` step runs after the consumer
            // took the items before it.
            Ok(Box::pin(futures_util::stream::iter(steps).filter_map(
                move |step| {
                    futures_util::future::ready(match step {
                        Step::Event(event) => Some(Ok(event)),
                        Step::Cancel => {
                            cancel.cancel();
                            None
                        }
                        Step::Fail(error) => Some(Err(error)),
                    })
                },
            )))
        }

        fn capabilities(&self) -> ModelCapabilities {
            ModelCapabilities::default()
        }
    }

    fn text(text: &str) -> Step {
        Step::Event(ModelEvent::TokenDelta { text: text.into() })
    }

    /// A tool call whose arguments are not complete JSON.
    fn partial_tool_call() -> Step {
        Step::Event(ModelEvent::ToolCallDelta {
            call_id: "c1".into(),
            name: Some("echo".into()),
            args_delta: r#"{"a":"#.into(),
        })
    }

    fn finish(reason: FinishReason) -> Step {
        Step::Event(ModelEvent::Finish { reason })
    }

    fn runtime_with(model: Arc<dyn Model>) -> TypedRuntime<()> {
        let mut def = def_with_tools(vec![]);
        def.model = model;
        TypedRuntime {
            registry: Arc::new(HashMap::from([("agent-1".to_owned(), Arc::new(def))])),
            ctx_factory: Arc::new(|_seed| Ok(())),
            posture: crate::worker::WorkerPosture::default(),
        }
    }

    async fn run_call_model(
        model: CutModel,
        cancel: CancellationToken,
    ) -> Result<ModelTurnResult, ActivityError> {
        runtime_with(Arc::new(model))
            .call_model("agent-1", ModelRequest::new(), cancel)
            .await
    }

    fn assert_interrupted(result: Result<ModelTurnResult, ActivityError>) {
        match result.expect_err("a cut turn must not be a success") {
            ActivityError::Application(app) => {
                assert!(!app.is_non_retryable());
                assert_eq!(app.type_name(), Some("ModelCallInterrupted"));
                assert_eq!(app.category(), ApplicationErrorCategory::Benign);
                assert!(app
                    .source_error()
                    .to_string()
                    .contains("cancelled before the turn was complete"));
            }
            other => panic!("expected ActivityError::Application, got {other:?}"),
        }
    }

    /// Assert a non-retryable failure and give its payload.
    fn assert_non_retryable(result: Result<ModelTurnResult, ActivityError>) -> ErrorKindPayload {
        match result.expect_err("the call must fail") {
            ActivityError::Application(app) => {
                assert!(app.is_non_retryable());
                serde_json::from_str(&app.source_error().to_string())
                    .expect("the message is an ErrorKindPayload")
            }
            other => panic!("expected ActivityError::Application, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn call_model_cancel_before_any_item_is_interrupted() {
        let model = CutModel::new(vec![Step::Cancel]);
        assert_interrupted(run_call_model(model, CancellationToken::new()).await);
    }

    #[tokio::test]
    async fn call_model_cancel_before_invoke_is_interrupted() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_interrupted(run_call_model(CutModel::new(vec![]), cancel).await);
    }

    #[tokio::test]
    async fn call_model_cancel_after_text_is_interrupted() {
        let model = CutModel::new(vec![text("cut "), Step::Cancel]);
        assert_interrupted(run_call_model(model, CancellationToken::new()).await);
    }

    #[tokio::test]
    async fn call_model_cancel_after_partial_tool_call_is_interrupted() {
        let model = CutModel::new(vec![partial_tool_call(), Step::Cancel]);
        assert_interrupted(run_call_model(model, CancellationToken::new()).await);
    }

    #[tokio::test]
    async fn call_model_invoke_error_after_cancel_is_interrupted() {
        let model = CutModel::new(vec![Step::Cancel]);
        *model.invoke_error.lock().unwrap() = Some(ModelError::Unavailable);
        assert_interrupted(run_call_model(model, CancellationToken::new()).await);
    }

    #[tokio::test]
    async fn call_model_stream_error_after_cancel_is_interrupted() {
        let model = CutModel::new(vec![
            text("cut "),
            Step::Cancel,
            Step::Fail(ModelError::Transport("boom".to_owned())),
        ]);
        assert_interrupted(run_call_model(model, CancellationToken::new()).await);
    }

    #[tokio::test]
    async fn call_model_finish_before_cancel_is_a_success() {
        let model = CutModel::new(vec![
            text("hello"),
            finish(FinishReason::Stop),
            Step::Cancel,
        ]);
        let result = run_call_model(model, CancellationToken::new())
            .await
            .expect("a turn with Finish is complete");

        assert_eq!(result.0.items.len(), 1);
        match &result.0.items[0] {
            Item::AssistantMessage { content, .. } => match &content[0] {
                ContentPart::Text { text } => assert_eq!(text, "hello"),
                other => panic!("expected Text, got {other:?}"),
            },
            other => panic!("expected AssistantMessage, got {other:?}"),
        }
        assert_eq!(result.0.finish_reason, FinishReason::Stop);
    }

    #[tokio::test]
    async fn call_model_broken_args_with_finish_and_cancel_is_non_retryable() {
        let model = CutModel::new(vec![
            partial_tool_call(),
            finish(FinishReason::ToolCalls),
            Step::Cancel,
        ]);
        let kind = assert_non_retryable(run_call_model(model, CancellationToken::new()).await);
        assert!(
            matches!(kind, ErrorKindPayload::Other { .. }),
            "got {kind:?}"
        );
    }

    #[tokio::test]
    async fn call_model_error_without_cancel_is_non_retryable() {
        let model = CutModel::new(vec![Step::Fail(ModelError::Transport("boom".to_owned()))]);
        let kind = assert_non_retryable(run_call_model(model, CancellationToken::new()).await);
        assert!(
            matches!(&kind, ErrorKindPayload::Model { message } if message.contains("boom")),
            "got {kind:?}"
        );
    }

    #[tokio::test]
    async fn call_model_stream_error_after_finish_and_cancel_is_non_retryable() {
        let model = CutModel::new(vec![
            text("hello"),
            finish(FinishReason::Stop),
            Step::Cancel,
            Step::Fail(ModelError::Transport("boom".to_owned())),
        ]);
        let kind = assert_non_retryable(run_call_model(model, CancellationToken::new()).await);
        assert!(
            matches!(&kind, ErrorKindPayload::Model { message } if message.contains("boom")),
            "got {kind:?}"
        );
    }

    // ---- invoke_tool_inner ----------------------------------------------

    struct EchoTool;

    #[async_trait::async_trait]
    impl Tool<()> for EchoTool {
        fn name(&self) -> &str {
            "echo"
        }
        fn description(&self) -> &str {
            "echoes its arguments back"
        }
        fn schema(&self) -> &serde_json::Value {
            static SCHEMA: OnceLock<serde_json::Value> = OnceLock::new();
            SCHEMA.get_or_init(|| json!({ "type": "object" }))
        }
        async fn invoke(
            &self,
            _ctx: &ToolContext<()>,
            args: serde_json::Value,
        ) -> Result<ToolOutput, ToolError> {
            Ok(ToolOutput::new(args))
        }
    }

    fn def_with_tools(tools: Vec<Arc<dyn Tool<()>>>) -> DurableAgentDef<()> {
        DurableAgentDef {
            name: "agent-1".to_owned(),
            instructions: Arc::new("system prompt".to_owned()),
            model: Arc::new(InvokeErrorModel),
            tools,
            plan: AgentPlan {
                tool_defs: Vec::new(),
                model_settings: ModelSettings::new(),
                output: None,
            },
        }
    }

    #[tokio::test]
    async fn invoke_tool_inner_echoes_args_round_trip() {
        let def = def_with_tools(vec![Arc::new(EchoTool)]);
        let run_ctx: RunContext<()> = RunContext::ephemeral(());
        let call = ToolCallRequest {
            call_id: "c1".to_owned(),
            name: "echo".to_owned(),
            args: json!({"x": 1}),
        };

        let outcome = invoke_tool_inner(&def, &run_ctx, call)
            .await
            .expect("no cancel occurred");

        assert_eq!(outcome.call_id, "c1");
        let parts = outcome.result.expect("echo tool call must succeed");
        match &parts[0] {
            ContentPart::Text { text } => assert!(text.contains('1')),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn invoke_tool_inner_unknown_tool_is_err_outcome_not_panic() {
        let def = def_with_tools(vec![]);
        let run_ctx: RunContext<()> = RunContext::ephemeral(());
        let call = ToolCallRequest {
            call_id: "c1".to_owned(),
            name: "does-not-exist".to_owned(),
            args: json!({}),
        };

        let outcome = invoke_tool_inner(&def, &run_ctx, call)
            .await
            .expect("no cancel occurred");

        assert_eq!(outcome.call_id, "c1");
        let message = outcome
            .result
            .expect_err("unknown tool must be an Err outcome, not a panic");
        assert!(message.contains("unknown tool"));
    }

    // ---- TypedRuntime::invoke_tool and a cancel --------------------------

    /// A tool that fires a token inside `invoke` and then returns a set result.
    struct CancelTool {
        /// The token to fire. `None` fires the token of the tool call itself.
        fire: Option<CancellationToken>,
        result: Mutex<Option<Result<ToolOutput, ToolError>>>,
    }

    impl CancelTool {
        fn new(fire: Option<CancellationToken>, result: Result<ToolOutput, ToolError>) -> Self {
            Self {
                fire,
                result: Mutex::new(Some(result)),
            }
        }
    }

    #[async_trait::async_trait]
    impl Tool<()> for CancelTool {
        fn name(&self) -> &str {
            "canceltool"
        }
        fn description(&self) -> &str {
            "fires a token and returns a set result"
        }
        fn schema(&self) -> &serde_json::Value {
            static SCHEMA: OnceLock<serde_json::Value> = OnceLock::new();
            SCHEMA.get_or_init(|| json!({ "type": "object" }))
        }
        async fn invoke(
            &self,
            ctx: &ToolContext<()>,
            _args: serde_json::Value,
        ) -> Result<ToolOutput, ToolError> {
            self.fire.as_ref().unwrap_or(ctx.cancel()).cancel();
            self.result.lock().unwrap().take().expect("one call only")
        }
    }

    /// A tool that only returns the error `boom`.
    struct FailTool;

    #[async_trait::async_trait]
    impl Tool<()> for FailTool {
        fn name(&self) -> &str {
            "canceltool"
        }
        fn description(&self) -> &str {
            "returns an error"
        }
        fn schema(&self) -> &serde_json::Value {
            static SCHEMA: OnceLock<serde_json::Value> = OnceLock::new();
            SCHEMA.get_or_init(|| json!({ "type": "object" }))
        }
        async fn invoke(
            &self,
            _ctx: &ToolContext<()>,
            _args: serde_json::Value,
        ) -> Result<ToolOutput, ToolError> {
            Err(boom())
        }
    }

    fn boom() -> ToolError {
        ToolError::Other(anyhow::anyhow!("boom"))
    }

    fn runtime_with_tool(
        tool: Arc<dyn Tool<()>>,
        posture: crate::worker::WorkerPosture<()>,
    ) -> TypedRuntime<()> {
        let def = def_with_tools(vec![tool]);
        TypedRuntime {
            registry: Arc::new(HashMap::from([("agent-1".to_owned(), Arc::new(def))])),
            ctx_factory: Arc::new(|_seed| Ok(())),
            posture,
        }
    }

    async fn run_invoke_tool(
        tool: impl Tool<()> + 'static,
        posture: crate::worker::WorkerPosture<()>,
        run_token: CancellationToken,
    ) -> Result<ToolCallOutcome, ActivityError> {
        let call = ToolCallRequest {
            call_id: "c1".to_owned(),
            name: "canceltool".to_owned(),
            args: json!({}),
        };
        runtime_with_tool(Arc::new(tool), posture)
            .invoke_tool("agent-1", call, None, run_token)
            .await
    }

    #[tokio::test]
    async fn invoke_tool_error_after_cancel_is_interrupted() {
        let token = CancellationToken::new();
        let tool = CancelTool::new(Some(token.clone()), Err(boom()));
        let error = run_invoke_tool(tool, Default::default(), token)
            .await
            .expect_err("a cancelled and failed call must not be a success");
        match error {
            ActivityError::Application(app) => {
                assert!(!app.is_non_retryable());
                assert_eq!(app.type_name(), Some("ToolCallInterrupted"));
                assert_eq!(app.category(), ApplicationErrorCategory::Benign);
                assert_eq!(
                    app.source_error().to_string(),
                    "the tool call was cancelled and ended with an error; \
                     it can have run in part: boom"
                );
            }
            other => panic!("expected ActivityError::Application, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn invoke_tool_ok_after_cancel_is_the_outcome() {
        let token = CancellationToken::new();
        let tool = CancelTool::new(Some(token.clone()), Ok(ToolOutput::new(json!("done"))));
        let outcome = run_invoke_tool(tool, Default::default(), token)
            .await
            .expect("an Ok result counts");
        assert!(outcome.result.is_ok(), "got {:?}", outcome.result);
    }

    #[tokio::test]
    async fn invoke_tool_error_without_cancel_is_the_outcome() {
        let outcome = run_invoke_tool(FailTool, Default::default(), CancellationToken::new())
            .await
            .expect("a tool error with no cancel is an outcome");
        assert_eq!(outcome.result.expect_err("the tool failed"), "boom");
    }

    #[tokio::test]
    async fn invoke_tool_that_cancels_its_own_token_is_the_outcome() {
        let tool = CancelTool::new(None, Err(boom()));
        let outcome = run_invoke_tool(tool, Default::default(), CancellationToken::new())
            .await
            .expect("only the run token marks an interrupted call");
        assert_eq!(outcome.result.expect_err("the tool failed"), "boom");
    }

    #[tokio::test]
    async fn invoke_tool_denied_after_cancel_is_the_outcome() {
        let token = CancellationToken::new();
        token.cancel();
        let posture = crate::worker::WorkerPosture::default()
            .with_permission_mode(paigasus_helikon_core::PermissionMode::DontAsk);
        let outcome = run_invoke_tool(FailTool, posture, token)
            .await
            .expect("a denial is an outcome");
        let message = outcome.result.expect_err("the call is denied");
        assert!(message.starts_with("permission denied"), "got {message}");
    }

    // ---- render_instructions_inner ---------------------------------------

    #[tokio::test]
    async fn render_instructions_inner_delegates_to_instructions() {
        let def = def_with_tools(vec![]);
        let run_ctx: RunContext<()> = RunContext::ephemeral(());

        let text = render_instructions_inner(&def, &run_ctx).await;

        assert_eq!(text, "system prompt");
    }

    // ---- TypedRuntime::run_context applies the worker posture ------------

    #[test]
    fn typed_runtime_run_context_applies_posture() {
        use crate::worker::WorkerPosture;
        use paigasus_helikon_core::{DenyRule, PermissionMode};
        let rt = TypedRuntime::<()> {
            registry: Arc::new(HashMap::new()),
            ctx_factory: Arc::new(|_seed| Ok(())),
            posture: WorkerPosture::default()
                .with_permission_mode(PermissionMode::Plan)
                .with_deny_rules(vec![DenyRule::tool("Bash")]),
        };
        let ctx = rt
            .run_context(None, CancellationToken::new())
            .expect("factory never rejects a seed here");
        assert_eq!(ctx.permission_mode(), PermissionMode::Plan);
        assert_eq!(ctx.deny_rules().len(), 1);
    }

    // ---- the privilege guard in a worker (SMA-998) -----------------------

    /// The decision of a worker with `posture` for the Bash line `command`. The
    /// call only authorizes the line. No command runs.
    async fn bash_decision(
        posture: crate::worker::WorkerPosture<()>,
        command: &str,
    ) -> paigasus_helikon_core::PermissionDecision {
        let rt = TypedRuntime::<()> {
            registry: Arc::new(HashMap::new()),
            ctx_factory: Arc::new(|_seed| Ok(())),
            posture,
        };
        rt.run_context(None, CancellationToken::new())
            .expect("factory never rejects a seed here")
            .authorize_tool(
                "Bash",
                paigasus_helikon_core::ToolEffect::SideEffect,
                &json!({ "command": command }),
            )
            .await
    }

    #[tokio::test]
    async fn the_default_posture_has_the_privilege_guard() {
        use crate::worker::WorkerPosture;
        use paigasus_helikon_core::PermissionDecision;
        let decision = bash_decision(WorkerPosture::default(), "sudo id").await;
        assert!(
            matches!(&decision, PermissionDecision::Deny { reason } if reason.contains("privilege escalation")),
            "{decision:?}"
        );
    }

    #[tokio::test]
    async fn the_opt_out_keeps_the_destructive_guards() {
        use crate::worker::WorkerPosture;
        use paigasus_helikon_core::{GuardRule, PermissionDecision};
        let posture = || {
            WorkerPosture::default()
                .without_default_guards()
                .with_guard_rules(GuardRule::destructive_defaults())
        };
        let decision = bash_decision(posture(), "sudo id").await;
        assert!(
            matches!(decision, PermissionDecision::Allow),
            "{decision:?}"
        );
        let decision = bash_decision(posture(), "rm -rf /").await;
        assert!(
            matches!(&decision, PermissionDecision::Deny { reason } if reason.contains("destructive command")),
            "{decision:?}"
        );
    }

    // ---- run_context: fallible seeded ctx factory (SMA-455) --------------

    #[tokio::test]
    async fn run_context_seed_error_is_non_retryable() {
        use crate::worker::{CtxSeedError, WorkerPosture};
        let rt = TypedRuntime::<()> {
            registry: Arc::new(HashMap::new()),
            ctx_factory: Arc::new(|_seed| Err(CtxSeedError::new("bad seed"))),
            posture: WorkerPosture::default(),
        };
        let err = match rt.run_context(Some(serde_json::json!({"x": 1})), CancellationToken::new())
        {
            Ok(_) => panic!("a rejected seed must be an Err"),
            Err(e) => e,
        };
        match err {
            ActivityError::Application(app) => assert!(
                app.is_non_retryable(),
                "seed-rejection activity errors must be non-retryable"
            ),
            other => panic!("expected ActivityError::Application, got {other:?}"),
        }
    }

    // ---- race_loop (SMA-455 Task 4) --------------------------------------

    #[tokio::test]
    async fn race_loop_awaits_work_after_cancel() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc as StdArc;
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let done = StdArc::new(AtomicBool::new(false));
        let done2 = StdArc::clone(&done);
        let cancelled_flag = StdArc::new(AtomicBool::new(false));
        let cf = StdArc::clone(&cancelled_flag);

        let work = async move {
            let _ = rx.await; // completes only after on_cancel fires tx
            done2.store(true, Ordering::SeqCst);
            7u8
        };
        let result = race_loop(
            work,
            async { /* cancelled: immediately */ },
            move || {
                cf.store(true, Ordering::SeqCst);
                let _ = tx.send(()); // let the work future wind down
            },
            None,
            || async {},
        )
        .await;

        assert_eq!(result, 7);
        assert!(cancelled_flag.load(Ordering::SeqCst), "on_cancel ran");
        assert!(
            done.load(Ordering::SeqCst),
            "work was awaited to completion, not dropped"
        );
    }

    #[tokio::test]
    async fn race_loop_heartbeats_until_work_done() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc as StdArc;
        let beats = StdArc::new(AtomicU32::new(0));
        let b2 = StdArc::clone(&beats);
        let work = async {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            1u8
        };
        let result = race_loop(
            work,
            std::future::pending::<()>(), // never cancelled
            || {},
            Some(std::time::Duration::from_millis(10)),
            move || {
                let b2 = StdArc::clone(&b2);
                async move {
                    b2.fetch_add(1, Ordering::SeqCst);
                }
            },
        )
        .await;
        assert_eq!(result, 1);
        assert!(
            beats.load(Ordering::SeqCst) >= 1,
            "at least one heartbeat fired"
        );
    }

    #[tokio::test]
    async fn race_loop_heartbeats_after_cancel() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc as StdArc;
        let beats = StdArc::new(AtomicU32::new(0));
        let b2 = StdArc::clone(&beats);
        let cancels = StdArc::new(AtomicU32::new(0));
        let c2 = StdArc::clone(&cancels);
        // The work ignores the cancel. It ends only after the second heartbeat,
        // so the test does not depend on real time.
        let second_beat = StdArc::new(tokio::sync::Notify::new());
        let notify = StdArc::clone(&second_beat);
        let work = async move {
            second_beat.notified().await;
            3u8
        };
        let race = race_loop(
            work,
            async { /* cancelled: immediately */ },
            move || {
                c2.fetch_add(1, Ordering::SeqCst);
            },
            Some(std::time::Duration::from_millis(10)),
            move || {
                let b2 = StdArc::clone(&b2);
                let notify = StdArc::clone(&notify);
                async move {
                    if b2.fetch_add(1, Ordering::SeqCst) == 1 {
                        notify.notify_one();
                    }
                }
            },
        );
        // Without heartbeats after the cancel, the work never ends. The long
        // timeout makes the test fail then, and not hang.
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), race)
            .await
            .expect("heartbeats continue after a cancel");
        assert_eq!(result, 3);
        let beats = beats.load(Ordering::SeqCst);
        assert!(
            beats >= 2,
            "heartbeats continue after a cancel, got {beats}"
        );
        assert_eq!(cancels.load(Ordering::SeqCst), 1, "on_cancel ran once");
    }

    #[tokio::test]
    async fn seeded_ctx_feeds_request_scoped_policy() {
        use crate::worker::WorkerPosture;
        use paigasus_helikon_core::{PermissionDecision, PermissionPolicy, RunContext, ToolEffect};

        struct Tenant {
            name: String,
        }
        struct TenantPolicy;
        #[async_trait]
        impl PermissionPolicy<Tenant> for TenantPolicy {
            async fn check(
                &self,
                ctx: &RunContext<Tenant>,
                _tool: &str,
                _args: &serde_json::Value,
            ) -> PermissionDecision {
                if ctx.user_ctx().name == "acme" {
                    PermissionDecision::Allow
                } else {
                    PermissionDecision::Deny {
                        reason: "not acme".to_owned(),
                    }
                }
            }
        }

        let rt = TypedRuntime::<Tenant> {
            registry: Arc::new(HashMap::new()),
            ctx_factory: Arc::new(|seed| {
                let name = seed
                    .and_then(|v| v.get("tenant").and_then(|t| t.as_str()).map(str::to_owned))
                    .unwrap_or_default();
                Ok(Tenant { name })
            }),
            posture: WorkerPosture::default().with_permission_policy(Arc::new(TenantPolicy)),
        };

        let acme = rt
            .run_context(
                Some(serde_json::json!({"tenant": "acme"})),
                CancellationToken::new(),
            )
            .expect("factory ok");
        assert!(matches!(
            acme.authorize_tool("AnyTool", ToolEffect::ReadOnly, &serde_json::json!({}))
                .await,
            PermissionDecision::Allow
        ));

        let other = rt
            .run_context(
                Some(serde_json::json!({"tenant": "evil"})),
                CancellationToken::new(),
            )
            .expect("factory ok");
        assert!(matches!(
            other
                .authorize_tool("AnyTool", ToolEffect::ReadOnly, &serde_json::json!({}))
                .await,
            PermissionDecision::Deny { .. }
        ));
    }
}
