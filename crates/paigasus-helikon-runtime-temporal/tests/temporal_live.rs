#![allow(missing_docs)]

//! Live Temporal integration tests for the durable runtime.
//!
//! NOT `#[ignore]`'d: they compile on every PR (so they cannot bit-rot) and
//! skip LOUDLY when no Temporal server is configured. Run against a local dev
//! server with `TEMPORAL_TEST_SERVER=<host:port>` (e.g. `localhost:7233`):
//!
//! ```text
//! temporal server start-dev --headless
//! TEMPORAL_TEST_SERVER=localhost:7233 \
//!   cargo test -p paigasus-helikon-runtime-temporal --test temporal_live -- --test-threads=1
//! ```
//!
//! Each test mints a unique task queue (uuid), so `--test-threads=1` is a
//! belt-and-braces guard for the shared dev server rather than a correctness
//! requirement. The headline test, [`crash_resume_mid_tool_call`], is the
//! SMA-332 acceptance criterion: it aborts a worker mid-tool-call and proves a
//! fresh worker on the same queue resumes the run from durable history (the
//! turn-0 model call is NOT re-executed) rather than restarting it.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::stream::FuturesUnordered;
use futures_util::{stream, StreamExt};
use paigasus_helikon_core::{
    AgentEvent, AgentInput, CancellationToken, ContentPart, ConversationSnapshot, FinishReason,
    Item, LlmAgent, MemorySession, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest,
    RunConfig, RunContext, RunError, RunResult, RunResultStreaming, Runner, SequenceId, Session,
    SessionError, SessionEvent, Tool, ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_temporal::claim_check::{ClaimCheckCodec, FsBlobStore};
use paigasus_helikon_runtime_temporal::error::{OutcomeUnknownReason, RunOutcomeUnknown};
use paigasus_helikon_runtime_temporal::runner::{TemporalRunner, TemporalRunnerConfig};
use paigasus_helikon_runtime_temporal::worker::{RetryPolicyConfig, TemporalAgentWorker};
use temporalio_client::errors::WorkflowQueryError;
use temporalio_client::grpc::WorkflowService;
use temporalio_client::tonic::IntoRequest;
use temporalio_client::{
    Client, ClientKeepAliveOptions, ClientOptions, Connection, ConnectionOptions, UntypedQuery,
    UntypedWorkflow, WorkflowFetchHistoryOptions, WorkflowQueryOptions, WorkflowTerminateOptions,
};
use temporalio_common::data_converters::{DataConverter, PayloadConverter, RawValue};
use temporalio_common::protos::temporal::api::{
    common::v1::WorkflowExecution,
    enums::v1::{PendingActivityState, WorkflowExecutionStatus},
    failure::v1::{failure::FailureInfo, Failure},
    history::v1::history_event::Attributes,
    workflow::v1::PendingActivityInfo,
    workflowservice::v1::{
        pause_activity_request, reset_activity_request, unpause_activity_request,
        DescribeWorkflowExecutionRequest, PauseActivityRequest, ResetActivityRequest,
        UnpauseActivityRequest,
    },
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;

// ---------------------------------------------------------------------------
// Env gate (loud-skip pattern; mirrors paigasus-helikon-tools/tests/forkd_live.rs)
// ---------------------------------------------------------------------------

/// Returns the configured Temporal server address (`host:port`), or prints a
/// loud skip message and returns `None`.
///
/// Set `HELIKON_REQUIRE_TEMPORAL=1` to turn that skip into a hard failure. CI
/// sets it (`.github/workflows/integration.yml`) because a skipped test *passes*
/// and `cargo test` captures a passing test's output — so without this, a job
/// that never reached a server is indistinguishable from a green one. Mirrors
/// the `HELIKON_REQUIRE_SANDBOX` guard in `paigasus-helikon-tools`.
fn gate() -> Option<String> {
    match std::env::var("TEMPORAL_TEST_SERVER") {
        Ok(addr) if !addr.is_empty() => Some(addr),
        _ => {
            if std::env::var("HELIKON_REQUIRE_TEMPORAL").as_deref() == Ok("1") {
                panic!(
                    "HELIKON_REQUIRE_TEMPORAL=1 but TEMPORAL_TEST_SERVER is unset or empty — \
                     the live Temporal suite would have skipped silently"
                );
            }
            eprintln!(
                "SKIPPED: set TEMPORAL_TEST_SERVER=<host:port> (e.g. localhost:7233) and start a \
                 dev server (`temporal server start-dev --headless`) to run the live Temporal suite"
            );
            None
        }
    }
}

/// Connect a fresh client to the `default` namespace on `addr`.
async fn connect(addr: &str) -> Client {
    connect_with(ConnectionOptions::new(target_url(addr)).build()).await
}

fn target_url(addr: &str) -> url::Url {
    url::Url::parse(&format!("http://{addr}")).expect("valid temporal target url")
}

/// [`connect`] with other connection options.
async fn connect_with(options: ConnectionOptions) -> Client {
    build_client(options, None).await
}

/// [`connect`] with a data converter. `None` gives the default converter.
async fn connect_converted(addr: &str, converter: Option<DataConverter>) -> Client {
    build_client(ConnectionOptions::new(target_url(addr)).build(), converter).await
}

async fn build_client(options: ConnectionOptions, converter: Option<DataConverter>) -> Client {
    let connection = Connection::connect(options)
        .await
        .expect("connect to the Temporal dev server");
    let client_options = ClientOptions::new("default")
        .maybe_data_converter(converter)
        .build();
    Client::new(connection, client_options).expect("build Temporal client")
}

/// A converter with a claim-check codec on a new `FsBlobStore` instance at `root`.
fn claim_check_converter(root: &Path) -> DataConverter {
    let store = FsBlobStore::open(root).expect("open the blob store");
    ClaimCheckCodec::new(Arc::new(store)).into_data_converter()
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Concatenate the text parts of a content vec.
fn text_of(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Poll until `path` exists or the deadline passes (panics on timeout).
async fn wait_for_file(path: &Path, within: Duration) {
    let start = std::time::Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < within,
            "timed out after {within:?} waiting for flag file {path:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A unique path under the temp dir that does not yet exist.
fn fresh_temp_path(prefix: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::remove_file(&p);
    p
}

/// A `Model` whose per-turn behavior is driven by the conversation it receives,
/// so it is deterministic under Temporal history replay:
///
/// - if `tool_name` is set and the request carries no `ToolResult` yet → emit
///   one tool call to `tool_name` (turn 0);
/// - otherwise → emit `final_text` and stop.
///
/// `calls` counts every `invoke`; `requests` records each request's messages.
/// Both are shared handles the test asserts on. Because a call served from
/// workflow history never reaches the worker, `calls` counts only turns that
/// actually executed a model activity — the crux of the crash-resume proof.
struct ScriptedModel {
    calls: Arc<AtomicU32>,
    requests: RequestLog,
    tool_name: Option<String>,
    final_text: String,
    /// The final turn also reports its token usage.
    reports_usage: bool,
}

/// Shared handle recording each model request's message list (one entry per
/// `invoke`).
type RequestLog = Arc<Mutex<Vec<Vec<Item>>>>;

/// Build a [`ScriptedModel`] plus its shared `(calls, requests)` handles.
fn scripted_model(
    tool_name: Option<&str>,
    final_text: &str,
) -> (ScriptedModel, Arc<AtomicU32>, RequestLog) {
    let calls = Arc::new(AtomicU32::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = ScriptedModel {
        calls: Arc::clone(&calls),
        requests: Arc::clone(&requests),
        tool_name: tool_name.map(str::to_owned),
        final_text: final_text.to_owned(),
        reports_usage: false,
    };
    (model, calls, requests)
}

#[async_trait]
impl Model for ScriptedModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.messages.clone());

        let has_tool_result = request
            .messages
            .iter()
            .any(|m| matches!(m, Item::ToolResult { .. }));

        let mut events: Vec<Result<ModelEvent, ModelError>> =
            match (&self.tool_name, has_tool_result) {
                (Some(tool), false) => vec![
                    Ok(ModelEvent::ToolCallDelta {
                        call_id: "c1".to_owned(),
                        name: Some(tool.clone()),
                        args_delta: "{}".to_owned(),
                    }),
                    Ok(ModelEvent::Finish {
                        reason: FinishReason::ToolCalls,
                    }),
                ],
                _ => vec![
                    Ok(ModelEvent::TokenDelta {
                        text: self.final_text.clone(),
                    }),
                    Ok(ModelEvent::Finish {
                        reason: FinishReason::Stop,
                    }),
                ],
            };
        if self.reports_usage && (has_tool_result || self.tool_name.is_none()) {
            events.insert(
                0,
                Ok(ModelEvent::Usage {
                    input_tokens: 11,
                    output_tokens: 7,
                    cached_input_tokens: None,
                    cache_creation_input_tokens: None,
                    reasoning_tokens: None,
                }),
            );
        }
        Ok(Box::pin(stream::iter(events)))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// Create the flag file `path`.
fn touch(path: &Path) {
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path);
}

/// A stream tail that waits for `cancel` and then ends with no item, as the
/// `Model::invoke` contract says. It runs `on_end` at that moment.
fn end_on_cancel(
    cancel: CancellationToken,
    on_end: impl FnOnce() + Send + 'static,
) -> BoxStream<'static, Result<ModelEvent, ModelError>> {
    Box::pin(
        stream::once(async move {
            cancel.cancelled().await;
            on_end();
        })
        .filter_map(|()| std::future::ready(None)),
    )
}

/// A `Model` whose activity blocks until the activity's own cancellation fires,
/// then ends its stream with no item (so the worker-side activity winds down
/// instead of orphaning). Touches `entered_path` when it starts, so a test can
/// wait until the run is genuinely mid-model-call before cancelling. Touches
/// `ended_path` when the stream ends.
struct BlockUntilCancelModel {
    entered_path: PathBuf,
    ended_path: PathBuf,
}

#[async_trait]
impl Model for BlockUntilCancelModel {
    async fn invoke(
        &self,
        _request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        // Signal "the model activity is running now".
        touch(&self.entered_path);
        let ended_path = self.ended_path.clone();
        Ok(end_on_cancel(cancel, move || touch(&ended_path)))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// A `Model` whose first call gives a part of a turn and then waits for the
/// cancel. Each later call gives a full turn.
///
/// The first call touches `entered_path`. `calls` counts every `invoke`.
struct CutThenReplyModel {
    calls: Arc<AtomicU32>,
    entered_path: PathBuf,
}

#[async_trait]
impl Model for CutThenReplyModel {
    async fn invoke(
        &self,
        _request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        let delta = |text: &str| {
            Ok(ModelEvent::TokenDelta {
                text: text.to_owned(),
            })
        };
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            touch(&self.entered_path);
            return Ok(Box::pin(
                stream::iter([delta("cut ")]).chain(end_on_cancel(cancel, || {})),
            ));
        }
        Ok(Box::pin(stream::iter([
            delta("full reply"),
            Ok(ModelEvent::Finish {
                reason: FinishReason::Stop,
            }),
        ])))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// A tool that blocks forever on its FIRST invocation across worker generations
/// (creating `flag_path`), then returns instantly on every subsequent one. The
/// flag lives on disk so it survives the in-process worker "crash" (task
/// `abort()`), making the retry — served by a fresh worker — return promptly.
/// `invocations` counts every `invoke` call.
struct BlockOnceTool {
    schema: serde_json::Value,
    flag_path: PathBuf,
    invocations: Arc<AtomicU32>,
}

/// Build a [`BlockOnceTool`] plus its shared invocation counter.
fn block_once_tool(flag_path: PathBuf) -> (BlockOnceTool, Arc<AtomicU32>) {
    let invocations = Arc::new(AtomicU32::new(0));
    let tool = BlockOnceTool {
        schema: serde_json::json!({ "type": "object" }),
        flag_path,
        invocations: Arc::clone(&invocations),
    };
    (tool, invocations)
}

#[async_trait]
impl Tool<()> for BlockOnceTool {
    fn name(&self) -> &str {
        "blockonce"
    }
    fn description(&self) -> &str {
        "blocks forever on its first invocation across worker generations, then returns instantly"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.invocations.fetch_add(1, Ordering::SeqCst);
        // `create_new` atomically claims the "first invocation" slot: it succeeds
        // exactly once (across all worker generations, since the flag is on
        // disk). The winner blocks forever and is aborted mid-block; the retry
        // finds the flag present and returns instantly.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.flag_path)
        {
            Ok(_) => {
                std::future::pending::<()>().await;
                unreachable!("pending() never resolves");
            }
            Err(_) => Ok(ToolOutput::new(serde_json::json!({ "ok": true }))),
        }
    }
}

/// A tool that returns instantly and counts its invocations.
struct EchoTool {
    schema: serde_json::Value,
    invocations: Arc<AtomicU32>,
}

/// Build an [`EchoTool`] plus its shared invocation counter.
fn echo_tool() -> (EchoTool, Arc<AtomicU32>) {
    let invocations = Arc::new(AtomicU32::new(0));
    let tool = EchoTool {
        schema: serde_json::json!({ "type": "object" }),
        invocations: Arc::clone(&invocations),
    };
    (tool, invocations)
}

#[async_trait]
impl Tool<()> for EchoTool {
    fn name(&self) -> &str {
        "echo"
    }
    fn description(&self) -> &str {
        "returns instantly"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.invocations.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput::new(serde_json::json!({ "echoed": true })))
    }
}

/// A `Model` whose `invoke` fails with a transport error — exercises the
/// non-retryable model-failure path (ADR-10) end-to-end so the workflow's
/// activity-failure cause-chain extraction can be validated live.
struct FailingModel;

#[async_trait]
impl Model for FailingModel {
    async fn invoke(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        Err(ModelError::Transport("connection lost".to_owned()))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// What a test can observe about the calls of a tool.
#[derive(Clone)]
struct ToolProbe {
    /// Counts every `invoke`.
    calls: Arc<AtomicU32>,
    /// A call creates this file when it starts.
    entered_path: PathBuf,
}

impl ToolProbe {
    fn new() -> Self {
        Self {
            calls: Arc::new(AtomicU32::new(0)),
            entered_path: fresh_temp_path("helikon-tool-entered"),
        }
    }

    /// Record one call. Returns the number of earlier calls.
    fn enter(&self) -> u32 {
        let earlier = self.calls.fetch_add(1, Ordering::SeqCst);
        touch(&self.entered_path);
        earlier
    }
}

/// A tool that blocks forever on EVERY invocation and ignores the cancel token.
/// Every activity attempt hits its start-to-close timeout, so with a small
/// `max_attempts` the tool activity fails at the infra level (exhausted
/// retries), exercising the workflow's tool-activity-failure fold-in path.
struct AlwaysBlockTool {
    schema: serde_json::Value,
    probe: ToolProbe,
}

#[async_trait]
impl Tool<()> for AlwaysBlockTool {
    fn name(&self) -> &str {
        "alwaysblock"
    }
    fn description(&self) -> &str {
        "blocks forever on every invocation"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.probe.enter();
        std::future::pending::<()>().await;
        unreachable!("pending() never resolves");
    }
}

/// A tool whose first call waits for the cancel and then returns an error. Each
/// later call returns `{"ok": true}`.
///
/// The first call creates `ended_path` when it sees the cancel.
struct CancelOnceTool {
    schema: serde_json::Value,
    probe: ToolProbe,
    ended_path: PathBuf,
}

#[async_trait]
impl Tool<()> for CancelOnceTool {
    fn name(&self) -> &str {
        "cancelonce"
    }
    fn description(&self) -> &str {
        "fails on its first call after a cancel, then returns instantly"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        if self.probe.enter() == 0 {
            ctx.cancel().cancelled().await;
            touch(&self.ended_path);
            return Err(ToolError::Other(anyhow::anyhow!("cancelled by the token")));
        }
        Ok(ToolOutput::new(serde_json::json!({ "ok": true })))
    }
}

/// The run time of a [`SlowTool`] call. It is longer than the heartbeat timeout.
const SLOW_TOOL_TIME: Duration = Duration::from_secs(30);

/// A tool that ignores the cancel token and returns `{"ok": true}` after
/// [`SLOW_TOOL_TIME`].
struct SlowTool {
    schema: serde_json::Value,
    probe: ToolProbe,
    /// `true` if the cancel token fired before the call returned.
    saw_cancel: Arc<AtomicBool>,
}

#[async_trait]
impl Tool<()> for SlowTool {
    fn name(&self) -> &str {
        "slow"
    }
    fn description(&self) -> &str {
        "ignores the cancel and returns late"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.probe.enter();
        tokio::time::sleep(SLOW_TOOL_TIME).await;
        self.saw_cancel
            .store(ctx.cancel().is_cancelled(), Ordering::SeqCst);
        Ok(ToolOutput::new(serde_json::json!({ "ok": true })))
    }
}

/// The size of the result of [`BigResultTool`]. It is above the blob size limit
/// of the dev server, which is 2 MiB for one payload.
const BIG_RESULT_BYTES: usize = 3 * 1024 * 1024;

/// The start of the result of [`BigResultTool`].
const BIG_RESULT_PREFIX: &str = "BIG-RESULT:";

/// The result of [`BigResultTool`], [`BIG_RESULT_BYTES`] bytes long.
fn big_result() -> String {
    let filler = "x".repeat(BIG_RESULT_BYTES - BIG_RESULT_PREFIX.len());
    format!("{BIG_RESULT_PREFIX}{filler}")
}

/// A tool that returns a string of [`BIG_RESULT_BYTES`] bytes.
struct BigResultTool {
    schema: serde_json::Value,
    calls: Arc<AtomicU32>,
}

#[async_trait]
impl Tool<()> for BigResultTool {
    fn name(&self) -> &str {
        "bigresult"
    }
    fn description(&self) -> &str {
        "returns a large string"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput::new(serde_json::Value::String(big_result())))
    }
}

/// A running worker on its own dedicated OS thread + tokio runtime.
///
/// The temporalio SDK worker future is `!Send` (its executor holds `Rc`/
/// `RefCell` state), so it cannot be `tokio::spawn`ed onto the shared
/// multi-thread test runtime — each worker generation gets its own thread with
/// its own runtime. [`WorkerHandle::stop`] simulates a worker "crash": it drops
/// the worker (abandoning any in-flight activity, which then re-dispatches on
/// its start-to-close timeout) and joins the thread so a fresh generation never
/// races a half-dead one.
struct WorkerHandle {
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WorkerHandle {
    /// Stop the worker (drop it) and wait for its thread to tear down. Async so
    /// the blocking join is offloaded off the test reactor.
    async fn stop(mut self) {
        let shutdown = self.shutdown.take();
        let thread = self.thread.take();
        let _ = tokio::task::spawn_blocking(move || {
            drop(shutdown); // dropping the sender resolves the worker's shutdown branch
            if let Some(t) = thread {
                let _ = t.join();
            }
        })
        .await;
    }
}

/// The activity settings that a test can change on its worker.
struct WorkerKnobs {
    tool_start_to_close: Duration,
    model_start_to_close: Duration,
    tool_max_attempts: u32,
    /// `None` keeps the default model retry policy.
    model_max_attempts: Option<u32>,
    /// `None` keeps heartbeats off.
    heartbeat: Option<Duration>,
    /// The root of the claim-check blob store. `None` gives no codec.
    blob_root: Option<PathBuf>,
}

/// Start a worker on `queue` serving `agent` (short activity timeouts + fast
/// tool retry policy) on a dedicated thread. It runs until [`WorkerHandle::stop`]
/// (or the process exits).
fn start_worker<M: Model + 'static>(
    addr: String,
    queue: String,
    agent: Arc<LlmAgent<(), M, String>>,
    tool_start_to_close: Duration,
    model_start_to_close: Duration,
    tool_max_attempts: u32,
) -> WorkerHandle {
    start_worker_with(
        addr,
        queue,
        agent,
        WorkerKnobs {
            tool_start_to_close,
            model_start_to_close,
            tool_max_attempts,
            model_max_attempts: None,
            heartbeat: None,
            blob_root: None,
        },
    )
}

/// [`start_worker`] with all of the [`WorkerKnobs`].
fn start_worker_with<M: Model + 'static>(
    addr: String,
    queue: String,
    agent: Arc<LlmAgent<(), M, String>>,
    knobs: WorkerKnobs,
) -> WorkerHandle {
    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("worker thread runtime builds");
        rt.block_on(async move {
            let mut builder = TemporalAgentWorker::builder::<()>()
                .task_queue(&queue)
                .client(
                    connect_converted(&addr, knobs.blob_root.as_deref().map(claim_check_converter))
                        .await,
                )
                .with_ctx(|| ())
                .register(agent)
                .expect("agent registers on the worker")
                .tool_start_to_close(knobs.tool_start_to_close)
                .model_start_to_close(knobs.model_start_to_close)
                .tool_retry_policy(RetryPolicyConfig {
                    initial_interval: Some(Duration::from_millis(200)),
                    maximum_attempts: Some(knobs.tool_max_attempts),
                    ..Default::default()
                });
            if let Some(attempts) = knobs.model_max_attempts {
                builder = builder.model_retry_policy(RetryPolicyConfig {
                    maximum_attempts: Some(attempts),
                    ..Default::default()
                });
            }
            if let Some(interval) = knobs.heartbeat {
                builder = builder.heartbeat_interval(interval);
            }
            let worker = builder.build().expect("worker builds");
            tokio::select! {
                res = worker.run() => { let _ = res; }
                _ = shutdown_rx => { /* "crash": drop the worker below */ }
            }
        });
    });
    WorkerHandle {
        shutdown: Some(shutdown_tx),
        thread: Some(thread),
    }
}

// ---------------------------------------------------------------------------
// Operator requests on a running activity (SMA-1020, SMA-1021)
// ---------------------------------------------------------------------------

/// The heartbeat interval. The activity sees an operator request only on a
/// heartbeat. A smaller value gives a short heartbeat timeout. That timeout
/// could hide the defect.
const HEARTBEAT: Duration = Duration::from_secs(5);

/// A run whose first call of one activity is in progress.
struct OperatorRun {
    client: Client,
    workflow_id: String,
    /// The short name of the activity, `call_model` or `invoke_tool`.
    activity: &'static str,
    /// Counts the calls of the model or of the tool that the activity runs.
    calls: Arc<AtomicU32>,
    entered_path: PathBuf,
    /// The cancel token of the run.
    cancel: CancellationToken,
    worker: WorkerHandle,
    run: tokio::task::JoinHandle<Result<RunResult, RunError>>,
}

impl OperatorRun {
    /// Start a run whose first model call gives only a part of a turn.
    async fn start_cut_turn(addr: &str, model_max_attempts: Option<u32>) -> Self {
        let entered_path = fresh_temp_path("helikon-cutturn-entered");
        let calls = Arc::new(AtomicU32::new(0));
        let agent = Arc::new(
            LlmAgent::builder::<()>()
                .name("cutturn")
                .model(CutThenReplyModel {
                    calls: Arc::clone(&calls),
                    entered_path: entered_path.clone(),
                })
                .build(),
        );
        let knobs = WorkerKnobs {
            tool_start_to_close: Duration::from_secs(5),
            model_start_to_close: Duration::from_secs(60),
            tool_max_attempts: 5,
            model_max_attempts,
            heartbeat: Some(HEARTBEAT),
            blob_root: None,
        };
        Self::start(addr, agent, knobs, "call_model", calls, entered_path).await
    }

    /// Start a run whose first model turn calls `tool`. Also returns the log of
    /// the model requests.
    async fn start_tool<T: Tool<()> + 'static>(
        addr: &str,
        tool: T,
        probe: &ToolProbe,
        tool_max_attempts: u32,
        tool_start_to_close: Duration,
    ) -> (Self, RequestLog) {
        let (model, _model_calls, requests) = scripted_model(Some(tool.name()), "done");
        let agent = Arc::new(
            LlmAgent::builder::<()>()
                .name("operated")
                .model(model)
                .tool(tool)
                .build(),
        );
        let knobs = WorkerKnobs {
            tool_start_to_close,
            model_start_to_close: Duration::from_secs(60),
            tool_max_attempts,
            model_max_attempts: None,
            heartbeat: Some(HEARTBEAT),
            blob_root: None,
        };
        let run = Self::start(
            addr,
            agent,
            knobs,
            "invoke_tool",
            Arc::clone(&probe.calls),
            probe.entered_path.clone(),
        )
        .await;
        (run, requests)
    }

    /// Start a worker and a run of `agent`, and wait until the first call creates
    /// `entered_path`.
    async fn start<M: Model + 'static>(
        addr: &str,
        agent: Arc<LlmAgent<(), M, String>>,
        knobs: WorkerKnobs,
        activity: &'static str,
        calls: Arc<AtomicU32>,
        entered_path: PathBuf,
    ) -> Self {
        let queue = format!("helikon-operator-{}", uuid::Uuid::new_v4());
        let workflow_id = format!("helikon-operator-run-{}", uuid::Uuid::new_v4());

        let worker = start_worker_with(addr.to_owned(), queue.clone(), Arc::clone(&agent), knobs);

        let mut config = TemporalRunnerConfig::new(queue);
        config.workflow_id = Some(workflow_id.clone());
        let runner = TemporalRunner::new(connect(addr).await, config);
        let cancel = CancellationToken::new();
        let cancel_for_run = cancel.clone();
        let run = tokio::spawn(async move {
            runner
                .run(
                    agent.as_ref(),
                    RunContext::ephemeral(()).with_cancel(cancel_for_run),
                    AgentInput::from_user_text("go"),
                    RunConfig::default(),
                )
                .await
        });

        wait_for_file(&entered_path, Duration::from_secs(30)).await;

        Self {
            client: connect(addr).await,
            workflow_id,
            activity,
            calls,
            entered_path,
            cancel,
            worker,
            run,
        }
    }

    fn service(&self) -> Box<dyn WorkflowService> {
        self.client.connection().workflow_service()
    }

    fn execution(&self) -> Option<WorkflowExecution> {
        Some(WorkflowExecution {
            workflow_id: self.workflow_id.clone(),
            run_id: String::new(),
        })
    }

    /// The pending activity of the type `self.activity`, if there is one.
    async fn pending_activity(&self) -> Option<PendingActivityInfo> {
        self.service()
            .describe_workflow_execution(
                DescribeWorkflowExecutionRequest {
                    namespace: "default".to_owned(),
                    execution: self.execution(),
                }
                .into_request(),
            )
            .await
            .expect("describe the workflow")
            .into_inner()
            .pending_activities
            .into_iter()
            .find(|info| {
                info.activity_type
                    .as_ref()
                    .is_some_and(|t| t.name.ends_with(self.activity))
            })
    }

    /// The full type name of the pending activity.
    async fn pending_activity_type(&self) -> String {
        self.pending_activity()
            .await
            .expect("the activity is pending")
            .activity_type
            .expect("a pending activity has a type")
            .name
    }

    /// Reset the pending activity of the workflow.
    ///
    /// Select it by its id. The server 1.31.2 does not know `match_all`.
    async fn reset_activity(&self) {
        let activity_id = self
            .pending_activity()
            .await
            .expect("no pending activity to reset")
            .activity_id;
        self.service()
            .reset_activity(
                ResetActivityRequest {
                    namespace: "default".to_owned(),
                    execution: self.execution(),
                    activity: Some(reset_activity_request::Activity::Id(activity_id)),
                    ..Default::default()
                }
                .into_request(),
            )
            .await
            .expect("reset the running activity");
    }

    /// Pause the pending activity of the workflow.
    async fn pause_activity(&self) {
        let activity_type = self.pending_activity_type().await;
        self.service()
            .pause_activity(
                PauseActivityRequest {
                    namespace: "default".to_owned(),
                    execution: self.execution(),
                    activity: Some(pause_activity_request::Activity::Type(activity_type)),
                    ..Default::default()
                }
                .into_request(),
            )
            .await
            .expect("pause the running activity");
    }

    /// Wait until the activity is paused. Then no attempt runs.
    async fn wait_paused(&self) -> PendingActivityInfo {
        let start = std::time::Instant::now();
        loop {
            let info = self
                .pending_activity()
                .await
                .expect("the paused activity stays pending, but it is complete");
            if info.state() == PendingActivityState::Paused {
                return info;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "the activity is not in the Paused state: {info:?}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Unpause the paused activity.
    async fn unpause_activity(&self) {
        let activity_type = self.pending_activity_type().await;
        self.service()
            .unpause_activity(
                UnpauseActivityRequest {
                    namespace: "default".to_owned(),
                    execution: self.execution(),
                    activity: Some(unpause_activity_request::Activity::Type(activity_type)),
                    ..Default::default()
                }
                .into_request(),
            )
            .await
            .expect("unpause the activity");
    }

    /// Wait for the end of the run. Call it only one time.
    async fn outcome(&mut self) -> Result<RunResult, RunError> {
        tokio::time::timeout(Duration::from_secs(60), &mut self.run)
            .await
            .expect("the run resolves within 60s")
            .expect("run task did not panic")
    }

    /// Stop the worker.
    async fn stop(self) -> (Client, String, u32) {
        self.worker.stop().await;
        let _ = std::fs::remove_file(&self.entered_path);
        let calls = self.calls.load(Ordering::SeqCst);
        (self.client, self.workflow_id, calls)
    }

    /// Wait for the end of the run, then stop the worker.
    async fn finish(mut self) -> (Result<RunResult, RunError>, Client, String, u32) {
        let result = self.outcome().await;
        let (client, workflow_id, calls) = self.stop().await;
        (result, client, workflow_id, calls)
    }
}

/// The text of the tool result that the model got in its second request.
fn tool_result_seen(requests: &RequestLog) -> String {
    let requests = requests.lock().unwrap();
    // A request can hold a result of 3 MB, so print only the count.
    assert!(
        requests.len() == 2,
        "two model requests, got {}",
        requests.len()
    );
    requests[1]
        .iter()
        .find_map(|item| match item {
            Item::ToolResult { content, .. } => Some(text_of(content)),
            _ => None,
        })
        .expect("the second model request has a tool result")
}

/// The type name of an application failure.
fn application_failure_type(failure: &Failure) -> Option<&str> {
    match failure.failure_info.as_ref()? {
        FailureInfo::ApplicationFailureInfo(info) => Some(&info.r#type),
        _ => None,
    }
}

/// The `type` of the `last_failure` on the `ActivityTaskStarted` event of the
/// first `activity` (`call_model` or `invoke_tool`). It is the failure of the
/// attempt before the last one.
async fn last_failure_type_of_activity(
    client: &Client,
    workflow_id: &str,
    activity: &str,
) -> Option<String> {
    let events = client
        .get_workflow_handle::<UntypedWorkflow>(workflow_id)
        .fetch_history(WorkflowFetchHistoryOptions::default())
        .into_events()
        .await
        .expect("fetch the workflow history");

    let scheduled_id = events
        .iter()
        .find_map(|event| match &event.attributes {
            Some(Attributes::ActivityTaskScheduledEventAttributes(a))
                if a.activity_type
                    .as_ref()
                    .is_some_and(|t| t.name.ends_with(activity)) =>
            {
                Some(event.event_id)
            }
            _ => None,
        })
        .expect("history has a scheduled activity of this type");

    let started = events
        .iter()
        .find_map(|event| match &event.attributes {
            Some(Attributes::ActivityTaskStartedEventAttributes(a))
                if a.scheduled_event_id == scheduled_id =>
            {
                Some(a)
            }
            _ => None,
        })
        .expect("history has a started activity of this type");

    started
        .last_failure
        .as_ref()
        .and_then(application_failure_type)
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Happy path: a two-turn run (tool call, then final text) completes with the
/// scripted final output, the model activity ran exactly twice, and the tool
/// ran once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn happy_path_tool_roundtrip() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-happy-{}", uuid::Uuid::new_v4());

    let (model, model_calls, _requests) = scripted_model(Some("echo"), "final-answer");
    let (tool, tool_invocations) = echo_tool();
    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("happy")
            .model(model)
            .tool(tool)
            .build(),
    );

    let worker = start_worker(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        Duration::from_secs(5),
        Duration::from_secs(10),
        5,
    );

    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let runner = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue.clone()),
    );
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        runner.run(
            agent.as_ref(),
            RunContext::ephemeral(()).with_session(Arc::clone(&session)),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("happy-path run completes within 60s");

    worker.stop().await;

    let run = result.expect("happy-path run is Ok");
    assert_eq!(run.final_output, "final-answer");
    assert_eq!(
        model_calls.load(Ordering::SeqCst),
        2,
        "one model call for the tool-call turn + one for the final turn"
    );
    assert_eq!(tool_invocations.load(Ordering::SeqCst), 1, "tool ran once");
    assert!(
        matches!(run.events.first(), Some(AgentEvent::RunStarted { .. })),
        "first event is RunStarted: {:?}",
        run.events
    );
    assert!(
        run.events.iter().any(|e| matches!(
            e,
            AgentEvent::ToolCallItem { .. } | AgentEvent::ToolOutputItem { .. }
        )),
        "events carry the tool round-trip: {:?}",
        run.events
    );
    assert!(
        matches!(run.events.last(), Some(AgentEvent::RunCompleted { .. })),
        "last event is RunCompleted: {:?}",
        run.events
    );
}

/// THE ACCEPTANCE CRITERION (SMA-332): a worker aborted mid-tool-call is
/// replaced by a fresh worker on the same queue, and the run resumes from
/// durable history rather than restarting.
///
/// Proof: the turn-0 `call_model` activity completed (and was written to
/// history) BEFORE the tool blocked, so on resume it is served from history and
/// the model is invoked exactly twice total (once per turn), never three times.
/// The tool is invoked twice: the blocked first attempt plus the successful
/// retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_resume_mid_tool_call() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-crash-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-blockonce");

    let (model, model_calls, _requests) = scripted_model(Some("blockonce"), "resumed-done");
    let (tool, tool_invocations) = block_once_tool(flag_path.clone());
    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("crasher")
            .model(model)
            .tool(tool)
            .build(),
    );

    // Start the run first (it starts the workflow on the server; the workflow
    // makes progress as soon as a worker polls the queue).
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let runner = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue.clone()),
    );
    let agent_for_run = Arc::clone(&agent);
    let run_handle = tokio::spawn(async move {
        runner
            .run(
                agent_for_run.as_ref(),
                RunContext::ephemeral(()).with_session(session),
                AgentInput::from_user_text("go"),
                RunConfig::default(),
            )
            .await
    });

    // Worker generation 1: picks up the run, completes turn-0 model call, then
    // blocks in the tool.
    let worker1 = start_worker(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        Duration::from_secs(5),
        Duration::from_secs(10),
        5,
    );

    // Wait until the tool is genuinely mid-block, then "crash" the worker.
    wait_for_file(&flag_path, Duration::from_secs(60)).await;
    worker1.stop().await;

    // Worker generation 2: fresh worker on the SAME queue. The tool's
    // start-to-close (5s) times out attempt 1, the retry lands here, and the
    // workflow replays turn-0 from history (model NOT re-invoked).
    let worker2 = start_worker(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        Duration::from_secs(5),
        Duration::from_secs(10),
        5,
    );

    let result = tokio::time::timeout(Duration::from_secs(120), run_handle)
        .await
        .expect("crash-resume run completes within 120s")
        .expect("run task did not panic");

    worker2.stop().await;
    let _ = std::fs::remove_file(&flag_path);

    let run = result.expect("run resumes and completes Ok after the crash");
    assert_eq!(run.final_output, "resumed-done");
    assert_eq!(
        model_calls.load(Ordering::SeqCst),
        2,
        "turn-0 call_model must be served from history (2 total = tool-call turn + final turn), \
         not re-executed on the fresh worker"
    );
    assert_eq!(
        tool_invocations.load(Ordering::SeqCst),
        2,
        "tool ran twice: the blocked first attempt + the successful retry"
    );
}

/// Cancelling a run mid-flight returns `Err(RunError::Cancelled)` and still
/// persists the first-turn user message to the session (finalize-on-every-exit).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_returns_cancelled_and_persists_partial() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-cancel-{}", uuid::Uuid::new_v4());
    let entered_path = fresh_temp_path("helikon-cancel-entered");
    let ended_path = fresh_temp_path("helikon-cancel-ended");

    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("canceller")
            .model(BlockUntilCancelModel {
                entered_path: entered_path.clone(),
                ended_path: ended_path.clone(),
            })
            .build(),
    );

    // Heartbeats let the activity see the cancel of the workflow.
    let worker = start_worker_with(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        WorkerKnobs {
            tool_start_to_close: Duration::from_secs(5),
            model_start_to_close: Duration::from_secs(60),
            tool_max_attempts: 5,
            model_max_attempts: None,
            heartbeat: Some(HEARTBEAT),
            blob_root: None,
        },
    );

    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let cancel = CancellationToken::new();
    let runner = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue.clone()),
    );
    let agent_for_run = Arc::clone(&agent);
    let session_for_run = Arc::clone(&session);
    let cancel_for_run = cancel.clone();
    let run_handle = tokio::spawn(async move {
        runner
            .run(
                agent_for_run.as_ref(),
                RunContext::ephemeral(())
                    .with_session(session_for_run)
                    .with_cancel(cancel_for_run),
                AgentInput::from_user_text("hello-cancel"),
                RunConfig::default(),
            )
            .await
    });

    // Wait until the model activity is running, then cancel the run.
    wait_for_file(&entered_path, Duration::from_secs(60)).await;
    cancel.cancel();

    let result = tokio::time::timeout(Duration::from_secs(60), run_handle)
        .await
        .expect("cancelled run resolves within 60s")
        .expect("run task did not panic");

    // Keep the worker until the model stream ends.
    wait_for_file(&ended_path, Duration::from_secs(30)).await;
    worker.stop().await;
    let _ = std::fs::remove_file(&entered_path);
    let _ = std::fs::remove_file(&ended_path);

    assert!(
        matches!(result, Err(RunError::Cancelled)),
        "a cancelled run maps to Err(RunError::Cancelled): {result:?}"
    );

    let snapshot = session.snapshot().await.expect("session snapshot readable");
    assert!(
        snapshot.messages.iter().any(|m| matches!(
            m,
            Item::UserMessage { content } if text_of(content) == "hello-cancel"
        )),
        "the first-turn user message must be persisted despite cancellation: {:?}",
        snapshot.messages
    );
}

/// Session round-trip: a second run on the same `MemorySession` sees the first
/// run's user + assistant items in its model request (persisted by the runner,
/// reloaded on the next run).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_round_trip() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-session-{}", uuid::Uuid::new_v4());

    let (model, _calls, requests) = scripted_model(None, "reply-one");
    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("session")
            .model(model)
            .build(),
    );

    let worker = start_worker(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        Duration::from_secs(5),
        Duration::from_secs(10),
        5,
    );

    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let runner = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue.clone()),
    );

    let r1 = tokio::time::timeout(
        Duration::from_secs(60),
        runner.run(
            agent.as_ref(),
            RunContext::ephemeral(()).with_session(Arc::clone(&session)),
            AgentInput::from_user_text("hello"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("run 1 within 60s");
    assert!(r1.is_ok(), "run 1 is Ok: {r1:?}");

    let r2 = tokio::time::timeout(
        Duration::from_secs(60),
        runner.run(
            agent.as_ref(),
            RunContext::ephemeral(()).with_session(Arc::clone(&session)),
            AgentInput::from_user_text("again"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("run 2 within 60s");
    assert!(r2.is_ok(), "run 2 is Ok: {r2:?}");

    worker.stop().await;

    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 2, "one model call per run: {reqs:?}");
    let turn2 = &reqs[1];
    assert!(
        turn2.iter().any(|m| matches!(
            m,
            Item::UserMessage { content } if text_of(content) == "hello"
        )),
        "run 2's request must include run 1's user message: {turn2:?}"
    );
    assert!(
        turn2.iter().any(|m| matches!(
            m,
            Item::AssistantMessage { content, .. } if text_of(content) == "reply-one"
        )),
        "run 2's request must include run 1's assistant reply: {turn2:?}"
    );
}

/// Checklist item 1: a real non-retryable model failure crosses the activity
/// boundary and its `ErrorKindPayload` JSON is extracted from the *right* level
/// of the failure cause-chain and parsed back — the run maps to
/// `Err(RunError::Agent(..))` carrying the original model message, and the JSON
/// envelope does NOT leak through (which is what a mis-targeted
/// `activity_failure_message` would produce).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn model_failure_maps_to_typed_agent_error() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-modelfail-{}", uuid::Uuid::new_v4());

    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("failer")
            .model(FailingModel)
            .build(),
    );

    let worker = start_worker(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        Duration::from_secs(5),
        Duration::from_secs(10),
        5,
    );

    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let runner = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue.clone()),
    );
    let result = tokio::time::timeout(
        Duration::from_secs(60),
        runner.run(
            agent.as_ref(),
            RunContext::ephemeral(()).with_session(Arc::clone(&session)),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("model-failure run resolves within 60s");

    worker.stop().await;

    let err = result.expect_err("a non-retryable model failure maps to Err");
    let message = match err {
        RunError::Agent(agent_err) => agent_err.to_string(),
        other => panic!("expected RunError::Agent, got {other:?}"),
    };
    assert!(
        message.contains("connection lost"),
        "the model error message must survive the cause-chain round-trip: {message:?}"
    );
    assert!(
        !message.contains("\"Model\""),
        "the ErrorKindPayload JSON must be parsed, not leaked as a raw string \
         (a mis-targeted activity_failure_message would leak it): {message:?}"
    );
}

/// Streamed twin of `model_failure_maps_to_typed_agent_error` (SMA-516). The
/// unit tests in `src/runner.rs` pin `into_streaming` in isolation; this is the
/// test of the typed error of `run_streamed` itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_model_failure_collects_the_typed_agent_error() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-streamfail-{}", uuid::Uuid::new_v4());

    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("failer")
            .model(FailingModel)
            .build(),
    );

    let worker = start_worker(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        Duration::from_secs(5),
        Duration::from_secs(10),
        5,
    );

    let live = TemporalRunnerConfig::new(queue.clone());
    let buffered = TemporalRunnerConfig::new(queue).without_live_events();
    for (path, config) in [("live", live), ("buffered", buffered)] {
        let session: Arc<dyn Session> = Arc::new(MemorySession::new());
        let runner = TemporalRunner::new(connect(&addr).await, config);
        let collected = tokio::time::timeout(Duration::from_secs(60), async {
            runner
                .run_streamed(
                    agent.as_ref(),
                    RunContext::ephemeral(()).with_session(Arc::clone(&session)),
                    AgentInput::from_user_text("go"),
                    RunConfig::default(),
                )
                .await
                .expect("only a session read failure is an outer Err")
                .collect()
                .await
        })
        .await
        .expect("streamed model-failure run resolves within 60s");

        match collected {
            Err(RunError::Agent(agent_err)) => {
                let message = agent_err.to_string();
                assert!(
                    message.contains("connection lost"),
                    "{path}: the model error message must survive into the typed error: {message:?}"
                );
                assert!(
                    !message.contains("\"Model\""),
                    "{path}: the ErrorKindPayload JSON must be parsed, not leaked as a raw string \
                     (a mis-targeted activity_failure_message would leak it): {message:?}"
                );
            }
            Err(other) => panic!("{path}: expected the typed RunError::Agent, got {other:?}"),
            Ok(_) => panic!("{path}: a failed run must never collect as Ok"),
        }
    }

    worker.stop().await;
}

/// Checklist item 4: a tool-activity INFRA failure (a tool that blocks forever,
/// so every attempt times out and retries exhaust) folds into the run rather
/// than hanging it or losing the session write. The failed tool result is fed
/// back to the model, which then completes the run — events preserved, session
/// persisted, no hang. (This is v0's fold-in behavior, not a terminal
/// run-failure.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_infra_failure_folds_into_run_and_persists() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-toolinfra-{}", uuid::Uuid::new_v4());

    let (model, _calls, _requests) = scripted_model(Some("alwaysblock"), "recovered");
    let probe = ToolProbe::new();
    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("toolfailer")
            .model(model)
            .tool(AlwaysBlockTool {
                schema: serde_json::json!({ "type": "object" }),
                probe: probe.clone(),
            })
            .build(),
    );

    // Short tool start-to-close + only 2 attempts so the infra failure surfaces
    // fast (~2 timeouts of 2s each) instead of hanging.
    let worker = start_worker(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        Duration::from_secs(2),
        Duration::from_secs(10),
        2,
    );

    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let runner = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue.clone()),
    );
    let result = tokio::time::timeout(
        Duration::from_secs(90),
        runner.run(
            agent.as_ref(),
            RunContext::ephemeral(()).with_session(Arc::clone(&session)),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("tool-infra-failure run resolves within 90s (no hang)");

    worker.stop().await;
    let _ = std::fs::remove_file(&probe.entered_path);

    let run = result.expect("run folds the tool failure and completes Ok");
    assert_eq!(run.final_output, "recovered");
    assert!(
        matches!(run.events.first(), Some(AgentEvent::RunStarted { .. })),
        "events preserved (starts with RunStarted): {:?}",
        run.events
    );
    assert!(
        matches!(run.events.last(), Some(AgentEvent::RunCompleted { .. })),
        "events preserved (ends with RunCompleted): {:?}",
        run.events
    );

    // Session write not lost: the first-turn user message is persisted.
    let snapshot = session.snapshot().await.expect("session snapshot readable");
    assert!(
        snapshot.messages.iter().any(|m| matches!(
            m,
            Item::UserMessage { content } if text_of(content) == "go"
        )),
        "the session write must not be lost: {:?}",
        snapshot.messages
    );
}

/// SMA-1020: an operator reset cancels the running model activity. The cut turn
/// must not count as a success. Temporal runs the model call again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reset_model_activity_reruns_the_turn() {
    let Some(addr) = gate() else {
        return;
    };
    let run = OperatorRun::start_cut_turn(&addr, None).await;
    run.reset_activity().await;

    let (result, client, workflow_id, calls) = run.finish().await;
    let result = result.expect("the run completes");
    assert_eq!(result.final_output, "full reply");
    assert_eq!(calls, 2);
    // Read the history. This proves that no timeout started attempt 2.
    assert_eq!(
        last_failure_type_of_activity(&client, &workflow_id, "call_model")
            .await
            .as_deref(),
        Some("ModelCallInterrupted")
    );
}

/// SMA-1020: an operator pause cancels the running model activity. After the
/// unpause, Temporal runs the model call again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paused_model_activity_reruns_the_turn_after_unpause() {
    let Some(addr) = gate() else {
        return;
    };
    // One attempt: the server does not check the attempt limit for a paused activity.
    let run = OperatorRun::start_cut_turn(&addr, Some(1)).await;
    run.pause_activity().await;
    let paused = run.wait_paused().await;
    assert_eq!(run.calls.load(Ordering::SeqCst), 1);
    // This proves that attempt 1 ended with the interrupted failure, and not
    // with a timeout. Read it before the unpause: the server (1.32.3) does not
    // keep it in the `ActivityTaskStarted` event of the next attempt.
    assert_eq!(
        paused
            .last_failure
            .as_ref()
            .and_then(application_failure_type),
        Some("ModelCallInterrupted")
    );

    run.unpause_activity().await;

    let (result, _client, _workflow_id, calls) = run.finish().await;
    let result = result.expect("the run completes");
    assert_eq!(result.final_output, "full reply");
    assert_eq!(calls, 2);
}

/// SMA-1020: a reset with one permitted attempt cannot run the model call again.
/// The run must fail, because no complete turn exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reset_with_one_attempt_fails_the_run() {
    let Some(addr) = gate() else {
        return;
    };
    let run = OperatorRun::start_cut_turn(&addr, Some(1)).await;
    run.reset_activity().await;

    let (result, _client, _workflow_id, calls) = run.finish().await;
    let err = result.expect_err("a cut turn must not complete the run");
    assert!(matches!(err, RunError::Agent(_)), "got {err:?}");
    assert!(
        err.to_string()
            .contains("cancelled before the turn was complete"),
        "got {err}"
    );
    assert_eq!(calls, 1);
}

/// The message of a tool call that was cancelled and that has no more attempts.
const CUT_TOOL_MESSAGE: &str = "it can have run in part: cancelled by the token";

/// A [`CancelOnceTool`] run with `tool_max_attempts`. Also returns the model
/// request log and the `ended_path` of the tool.
async fn start_cancel_once_run(
    addr: &str,
    tool_max_attempts: u32,
) -> (OperatorRun, RequestLog, PathBuf) {
    let probe = ToolProbe::new();
    let ended_path = fresh_temp_path("helikon-tool-ended");
    let tool = CancelOnceTool {
        schema: serde_json::json!({ "type": "object" }),
        probe: probe.clone(),
        ended_path: ended_path.clone(),
    };
    let (run, requests) = OperatorRun::start_tool(
        addr,
        tool,
        &probe,
        tool_max_attempts,
        Duration::from_secs(60),
    )
    .await;
    (run, requests, ended_path)
}

/// SMA-1021: an operator reset cancels the running tool activity. The tool error
/// after the cancel must not reach the model. Temporal runs the tool call again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reset_tool_activity_reruns_the_call() {
    let Some(addr) = gate() else {
        return;
    };
    let (run, requests, ended_path) = start_cancel_once_run(&addr, 5).await;
    run.reset_activity().await;

    let (result, client, workflow_id, calls) = run.finish().await;
    let _ = std::fs::remove_file(&ended_path);
    assert_eq!(result.expect("the run completes").final_output, "done");
    let seen = tool_result_seen(&requests);
    assert_eq!(calls, 2, "the model saw: {seen}");
    assert!(seen.contains(r#"{"ok":true}"#), "the model saw: {seen}");
    assert!(!seen.contains("cancelled"), "the model saw: {seen}");
    // Read the history. This proves that no timeout started attempt 2.
    assert_eq!(
        last_failure_type_of_activity(&client, &workflow_id, "invoke_tool")
            .await
            .as_deref(),
        Some("ToolCallInterrupted")
    );
}

/// SMA-1021: an operator pause cancels the running tool activity. After the
/// unpause, Temporal runs the tool call again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paused_tool_activity_reruns_the_call_after_unpause() {
    let Some(addr) = gate() else {
        return;
    };
    let (run, requests, ended_path) = start_cancel_once_run(&addr, 5).await;
    run.pause_activity().await;
    let paused = run.wait_paused().await;
    assert_eq!(run.calls.load(Ordering::SeqCst), 1);
    // This proves that attempt 1 ended with the interrupted failure, and not
    // with a timeout.
    assert_eq!(
        paused
            .last_failure
            .as_ref()
            .and_then(application_failure_type),
        Some("ToolCallInterrupted")
    );

    run.unpause_activity().await;

    let (result, _client, _workflow_id, calls) = run.finish().await;
    let _ = std::fs::remove_file(&ended_path);
    assert_eq!(result.expect("the run completes").final_output, "done");
    let seen = tool_result_seen(&requests);
    assert_eq!(calls, 2, "the model saw: {seen}");
    assert!(seen.contains(r#"{"ok":true}"#), "the model saw: {seen}");
}

/// SMA-1021: with one permitted attempt, a pause does not run the tool again.
/// The server must not wait for an unpause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_with_one_tool_attempt_does_not_rerun() {
    let Some(addr) = gate() else {
        return;
    };
    let (run, requests, ended_path) = start_cancel_once_run(&addr, 1).await;
    run.pause_activity().await;

    let (result, _client, _workflow_id, calls) = run.finish().await;
    let _ = std::fs::remove_file(&ended_path);
    assert_eq!(result.expect("the run completes").final_output, "done");
    let seen = tool_result_seen(&requests);
    assert_eq!(calls, 1, "the model saw: {seen}");
    assert!(seen.contains(CUT_TOOL_MESSAGE), "the model saw: {seen}");
}

/// SMA-1021: with one permitted attempt, a reset does not run the tool again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reset_with_one_tool_attempt_does_not_rerun() {
    let Some(addr) = gate() else {
        return;
    };
    let (run, requests, ended_path) = start_cancel_once_run(&addr, 1).await;
    run.reset_activity().await;

    let (result, _client, _workflow_id, calls) = run.finish().await;
    let _ = std::fs::remove_file(&ended_path);
    assert_eq!(result.expect("the run completes").final_output, "done");
    let seen = tool_result_seen(&requests);
    assert_eq!(calls, 1, "the model saw: {seen}");
    assert!(seen.contains(CUT_TOOL_MESSAGE), "the model saw: {seen}");
}

/// SMA-1021: an operator reset cancels a tool that ignores the cancel. The tool
/// runs longer than the heartbeat timeout. The heartbeats continue, so the server
/// accepts its result and does not run the tool again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reset_tool_that_ignores_the_cancel_keeps_its_result() {
    let Some(addr) = gate() else {
        return;
    };
    let probe = ToolProbe::new();
    let saw_cancel = Arc::new(AtomicBool::new(false));
    let tool = SlowTool {
        schema: serde_json::json!({ "type": "object" }),
        probe: probe.clone(),
        saw_cancel: Arc::clone(&saw_cancel),
    };
    let (run, requests) =
        OperatorRun::start_tool(&addr, tool, &probe, 5, Duration::from_secs(60)).await;
    run.reset_activity().await;

    let (result, _client, _workflow_id, calls) = run.finish().await;
    assert_eq!(result.expect("the run completes").final_output, "done");
    let seen = tool_result_seen(&requests);
    assert_eq!(calls, 1, "the model saw: {seen}");
    assert!(seen.contains(r#"{"ok":true}"#), "the model saw: {seen}");
    assert!(
        saw_cancel.load(Ordering::SeqCst),
        "the cancel reached the tool"
    );
}

/// SMA-1021: the server runs no timeout for a paused activity. After the
/// unpause, the start-to-close timeout ends the attempt. With one permitted
/// attempt, the tool does not run again.
///
/// The heartbeat timer is the earliest timer when the pause starts. Thus server
/// 1.31.2 also makes a new timer after the unpause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paused_tool_with_one_attempt_times_out_after_the_unpause() {
    let Some(addr) = gate() else {
        return;
    };
    let probe = ToolProbe::new();
    let tool = AlwaysBlockTool {
        schema: serde_json::json!({ "type": "object" }),
        probe: probe.clone(),
    };
    let (run, requests) =
        OperatorRun::start_tool(&addr, tool, &probe, 1, Duration::from_secs(20)).await;
    // The attempt started before this moment.
    let started = tokio::time::Instant::now();
    run.pause_activity().await;

    // Wait until after the start-to-close timeout.
    tokio::time::sleep_until(started + Duration::from_secs(25)).await;
    let info = run
        .pending_activity()
        .await
        .expect("the paused activity stays pending");
    // The state is `PauseRequested` while the attempt runs.
    assert!(info.paused, "the activity is paused: {info:?}");
    assert_eq!(info.attempt, 1, "{info:?}");
    assert_eq!(run.calls.load(Ordering::SeqCst), 1);
    run.unpause_activity().await;

    let (result, _client, _workflow_id, calls) = run.finish().await;
    assert_eq!(result.expect("the run completes").final_output, "done");
    let seen = tool_result_seen(&requests);
    assert_eq!(calls, 1, "the model saw: {seen}");
    assert!(
        seen.contains("tool activity failed"),
        "the model saw: {seen}"
    );
    // The server gives the text of the timeout. Check only the common word.
    assert!(
        seen.to_lowercase().contains("timeout"),
        "the failure is not a timeout: {seen}"
    );
}

/// SMA-1021: a cancel of the full run during a tool call ends the run as
/// cancelled. The tool does not run again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_a_tool_call_returns_cancelled() {
    let Some(addr) = gate() else {
        return;
    };
    let (mut run, _requests, ended_path) = start_cancel_once_run(&addr, 5).await;
    run.cancel.cancel();

    let result = run.outcome().await;
    // Keep the worker until the tool ends.
    wait_for_file(&ended_path, Duration::from_secs(30)).await;
    // Keep the worker longer. A retry can start only after the initial retry
    // interval (200 ms). A stopped worker cannot run it, so `calls == 1` would
    // not find a second run.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (_client, _workflow_id, calls) = run.stop().await;
    let _ = std::fs::remove_file(&ended_path);

    assert!(
        matches!(result, Err(RunError::Cancelled)),
        "a cancelled run maps to Err(RunError::Cancelled): {result:?}"
    );
    assert_eq!(calls, 1);
}

// ---------------------------------------------------------------------------
// The live events query (SMA-459)
// ---------------------------------------------------------------------------

/// Send the query `name` with offset 0 to the run `workflow_id`. Returns the
/// JSON of the result.
async fn query_events(
    client: &Client,
    workflow_id: &str,
    name: &str,
) -> Result<serde_json::Value, WorkflowQueryError> {
    let input = RawValue::from_value(
        &serde_json::json!({ "offset": 0 }),
        &PayloadConverter::default(),
    );
    let result = client
        .get_workflow_handle::<UntypedWorkflow>(workflow_id)
        .query(
            UntypedQuery::new(name),
            input,
            WorkflowQueryOptions::default(),
        )
        .await?;
    Ok(serde_json::from_slice(&result.payloads[0].data).expect("the result is JSON"))
}

/// The `type` tag of each event in a page.
fn event_types(page: &serde_json::Value) -> Vec<&str> {
    page["events"]
        .as_array()
        .expect("a page has events")
        .iter()
        .map(|event| event["type"].as_str().expect("an event has a type"))
        .collect()
}

/// A query gives the events of a run while a tool call is in progress. A new
/// worker gives the same events from a replay of the history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_query_returns_events_during_a_blocked_tool() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-live-{}", uuid::Uuid::new_v4());
    let workflow_id = format!("helikon-live-run-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-live-blockonce");

    let (model, _model_calls, _requests) = scripted_model(Some("blockonce"), "live-done");
    let (tool, _tool_invocations) = block_once_tool(flag_path.clone());
    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("live")
            .model(model)
            .tool(tool)
            .build(),
    );

    let mut config = TemporalRunnerConfig::new(queue.clone());
    config.workflow_id = Some(workflow_id.clone());
    let runner = TemporalRunner::new(connect(&addr).await, config);
    let agent_for_run = Arc::clone(&agent);
    let run_handle = tokio::spawn(async move {
        runner
            .run(
                agent_for_run.as_ref(),
                RunContext::ephemeral(()),
                AgentInput::from_user_text("go"),
                RunConfig::default(),
            )
            .await
    });

    let worker = start_worker(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        Duration::from_secs(10),
        Duration::from_secs(10),
        5,
    );
    wait_for_file(&flag_path, Duration::from_secs(60)).await;

    let client = connect(&addr).await;
    let page = query_events(&client, &workflow_id, "live_events")
        .await
        .expect("the query succeeds during the tool call");
    let types = event_types(&page);
    assert_eq!(types.first(), Some(&"run_started"), "{types:?}");
    assert!(types.contains(&"tool_call_item"), "{types:?}");
    assert!(!types.contains(&"tool_output_item"), "{types:?}");
    assert_eq!(page["has_more"], false);

    let unknown = query_events(&client, &workflow_id, "no_such_query")
        .await
        .expect_err("an unknown query fails");
    assert!(
        matches!(
            &unknown,
            WorkflowQueryError::Rpc(status)
                if status.code() == temporalio_client::tonic::Code::InvalidArgument
        ),
        "{unknown:?}"
    );

    // The first tool attempt times out after 10 s and the retry returns.
    let run = tokio::time::timeout(Duration::from_secs(120), run_handle)
        .await
        .expect("the run completes within 120s")
        .expect("run task did not panic")
        .expect("the run is Ok");
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);

    // A new worker has no cached state. It replays the history for the query.
    let worker = start_worker(
        addr.clone(),
        queue,
        Arc::clone(&agent),
        Duration::from_secs(10),
        Duration::from_secs(10),
        5,
    );
    let replayed = tokio::time::timeout(
        Duration::from_secs(60),
        query_events(&client, &workflow_id, "live_events"),
    )
    .await
    .expect("the query after the run resolves within 60s")
    .expect("the query succeeds after the run");
    worker.stop().await;

    let outcome_events = serde_json::to_value(&run.events).expect("serialize the events");
    let (terminal, earlier) = outcome_events
        .as_array()
        .expect("an array of events")
        .split_last()
        .expect("the run has events");
    assert_eq!(terminal["type"], "run_completed");
    assert_eq!(replayed["events"].as_array(), Some(&earlier.to_vec()));
}

// ---------------------------------------------------------------------------
// Live events from `run_streamed` (SMA-459)
// ---------------------------------------------------------------------------

/// The time limit of one step of a streamed test.
const STREAM_STEP: Duration = Duration::from_secs(60);

/// An agent whose first turn calls `tool`, then answers `final_text`.
fn tool_agent<T: Tool<()> + 'static>(
    name: &str,
    tool: T,
    final_text: &str,
) -> Arc<LlmAgent<(), ScriptedModel, String>> {
    let (model, _calls, _requests) = scripted_model(Some(tool.name()), final_text);
    Arc::new(
        LlmAgent::builder::<()>()
            .name(name)
            .model(model)
            .tool(tool)
            .build(),
    )
}

/// A worker whose tool attempt times out after `tool_start_to_close`. A
/// [`BlockOnceTool`] thus blocks for that time.
fn stream_worker<M: Model + 'static>(
    addr: &str,
    queue: &str,
    agent: &Arc<LlmAgent<(), M, String>>,
    tool_start_to_close: Duration,
) -> WorkerHandle {
    start_worker(
        addr.to_owned(),
        queue.to_owned(),
        Arc::clone(agent),
        tool_start_to_close,
        Duration::from_secs(10),
        5,
    )
}

/// Call `run_streamed`.
async fn start_stream<M: Model + 'static>(
    runner: &TemporalRunner,
    agent: &LlmAgent<(), M, String>,
    ctx: RunContext<()>,
    text: &str,
) -> RunResultStreaming {
    tokio::time::timeout(
        STREAM_STEP,
        runner.run_streamed(
            agent,
            ctx,
            AgentInput::from_user_text(text),
            RunConfig::default(),
        ),
    )
    .await
    .expect("run_streamed returns in time")
    .expect("run_streamed is Ok")
}

fn in_session(session: &Arc<dyn Session>) -> RunContext<()> {
    RunContext::ephemeral(()).with_session(Arc::clone(session))
}

fn is_tool_call(event: &AgentEvent) -> bool {
    matches!(event, AgentEvent::ToolCallItem { .. })
}

fn is_tool_output(event: &AgentEvent) -> bool {
    matches!(event, AgentEvent::ToolOutputItem { .. })
}

/// Read `stream` up to the first event that `wanted` accepts.
async fn read_until(
    stream: &mut RunResultStreaming,
    wanted: fn(&AgentEvent) -> bool,
) -> Vec<AgentEvent> {
    let mut read = Vec::new();
    loop {
        let event = tokio::time::timeout(STREAM_STEP, stream.events.next())
            .await
            .expect("the next event arrives in time")
            .unwrap_or_else(|| panic!("the stream ended early: {read:?}"));
        let done = wanted(&event);
        read.push(event);
        if done {
            return read;
        }
    }
}

/// Read `stream` to its end.
async fn drain(stream: RunResultStreaming) -> Vec<AgentEvent> {
    tokio::time::timeout(Duration::from_secs(120), stream.events.collect())
        .await
        .expect("the stream ends in time")
}

fn count(events: &[AgentEvent], wanted: fn(&AgentEvent) -> bool) -> usize {
    events.iter().filter(|event| wanted(event)).count()
}

/// The error of the one terminal event, which must be the last event.
fn run_failed_error(events: &[AgentEvent]) -> &str {
    assert_eq!(count(events, AgentEvent::is_terminal), 1, "{events:?}");
    match events.last() {
        Some(AgentEvent::RunFailed { error }) => error,
        other => panic!("expected RunFailed last, got {other:?}"),
    }
}

/// Wait until the session holds an assistant message.
async fn wait_for_reply(session: &Arc<dyn Session>) -> Vec<Item> {
    tokio::time::timeout(STREAM_STEP, async {
        loop {
            let snapshot = session.snapshot().await.expect("session snapshot");
            if snapshot
                .messages
                .iter()
                .any(|m| matches!(m, Item::AssistantMessage { .. }))
            {
                return snapshot.messages;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the session gets the reply")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_run_delivers_events_while_a_tool_blocks() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-stream-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-stream-blockonce");
    let (tool, invocations) = block_once_tool(flag_path.clone());
    let agent = tool_agent("streamer", tool, "stream-done");
    let worker = stream_worker(&addr, &queue, &agent, Duration::from_secs(10));
    let runner = TemporalRunner::new(connect(&addr).await, TemporalRunnerConfig::new(queue));

    let mut stream = start_stream(&runner, &agent, RunContext::ephemeral(()), "go").await;
    wait_for_file(&flag_path, Duration::from_secs(60)).await;
    let early = read_until(&mut stream, is_tool_call).await;
    assert_eq!(invocations.load(Ordering::SeqCst), 1, "the call blocks");
    assert_eq!(count(&early, is_tool_output), 0, "{early:?}");
    assert_eq!(count(&early, AgentEvent::is_terminal), 0, "{early:?}");

    let rest = drain(stream).await;
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);
    assert!(
        matches!(rest.last(), Some(AgentEvent::RunCompleted { .. })),
        "{rest:?}"
    );
}

/// The live run gets events during the tool block. The buffered run does not
/// block, because the flag file then exists. The events are still the same. The
/// buffered run also stores its session before `run_streamed` returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_and_buffered_streams_are_equal() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-equal-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-equal-blockonce");
    let (tool, _invocations) = block_once_tool(flag_path.clone());
    let (mut model, _calls, _requests) = scripted_model(Some(tool.name()), "equal-done");
    model.reports_usage = true;
    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("equal")
            .model(model)
            .tool(tool)
            .build(),
    );
    let worker = stream_worker(&addr, &queue, &agent, Duration::from_secs(5));
    let live = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue.clone()),
    );
    let buffered = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue).without_live_events(),
    );

    let mut results = Vec::new();
    for (runner, is_buffered) in [(&live, false), (&buffered, true)] {
        let session: Arc<dyn Session> = Arc::new(MemorySession::new());
        let stream = start_stream(runner, &agent, in_session(&session), "go").await;
        if is_buffered {
            // Nothing read the stream yet.
            let messages = session.snapshot().await.expect("session snapshot").messages;
            assert!(
                matches!(
                    messages.last(),
                    Some(Item::AssistantMessage { content, .. })
                        if text_of(content) == "equal-done"
                ),
                "{messages:?}"
            );
        }
        let result = tokio::time::timeout(Duration::from_secs(120), stream.collect())
            .await
            .expect("collect ends in time")
            .expect("the run is Ok");
        results.push((
            serde_json::to_value(&result.events).expect("serialize the events"),
            result.final_output,
            serde_json::to_value(result.usage).expect("serialize the usage"),
        ));
    }
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);

    assert_eq!(results[0].1, "equal-done");
    assert_eq!(results[0].2["input_tokens"], 11, "{}", results[0].2);
    assert_eq!(results[0].2["output_tokens"], 7, "{}", results[0].2);
    assert_eq!(results[0], results[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_crash_resume_has_no_duplicate() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-streamcrash-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-streamcrash-blockonce");
    let (tool, invocations) = block_once_tool(flag_path.clone());
    let agent = tool_agent("streamcrash", tool, "resumed-done");
    let runner = TemporalRunner::new(
        connect(&addr).await,
        TemporalRunnerConfig::new(queue.clone()),
    );

    let mut stream = start_stream(&runner, &agent, RunContext::ephemeral(()), "go").await;
    let worker1 = stream_worker(&addr, &queue, &agent, Duration::from_secs(10));
    wait_for_file(&flag_path, Duration::from_secs(60)).await;
    // The call arrives live, before the crash.
    let mut events = read_until(&mut stream, is_tool_call).await;
    assert_eq!(invocations.load(Ordering::SeqCst), 1);
    worker1.stop().await;

    let worker2 = stream_worker(&addr, &queue, &agent, Duration::from_secs(10));
    events.extend(drain(stream).await);
    worker2.stop().await;
    let _ = std::fs::remove_file(&flag_path);

    assert_eq!(invocations.load(Ordering::SeqCst), 2);
    assert_eq!(count(&events, is_tool_call), 1, "{events:?}");
    assert_eq!(count(&events, is_tool_output), 1, "{events:?}");
    assert_eq!(count(&events, AgentEvent::is_terminal), 1, "{events:?}");
    assert!(
        matches!(events.first(), Some(AgentEvent::RunStarted { .. })),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(AgentEvent::RunCompleted { .. })),
        "{events:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_stream_still_stores_the_session() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-drop-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-drop-blockonce");
    let (tool, _invocations) = block_once_tool(flag_path.clone());
    let agent = tool_agent("dropper", tool, "drop-done");
    let worker = stream_worker(&addr, &queue, &agent, Duration::from_secs(10));
    let runner = TemporalRunner::new(connect(&addr).await, TemporalRunnerConfig::new(queue));
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());

    let mut stream = start_stream(&runner, &agent, in_session(&session), "go").await;
    read_until(&mut stream, is_tool_call).await;
    assert!(
        session.events(None).await.expect("session").is_empty(),
        "the run is in progress at the drop"
    );
    drop(stream);

    let messages = wait_for_reply(&session).await;
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);

    assert!(
        matches!(
            messages.as_slice(),
            [
                Item::UserMessage { .. },
                Item::ToolCall { .. },
                Item::ToolResult { .. },
                Item::AssistantMessage { content, .. },
            ] if text_of(content) == "drop-done"
        ),
        "{messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_cancel_after_a_tool_call_ends_cancelled() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-streamcancel-{}", uuid::Uuid::new_v4());
    let probe = ToolProbe::new();
    let ended_path = fresh_temp_path("helikon-streamcancel-ended");
    let tool = CancelOnceTool {
        schema: serde_json::json!({ "type": "object" }),
        probe: probe.clone(),
        ended_path: ended_path.clone(),
    };
    let agent = tool_agent("streamcancel", tool, "unused");
    // Heartbeats let the activity see the cancel of the workflow.
    let worker = start_worker_with(
        addr.clone(),
        queue.clone(),
        Arc::clone(&agent),
        WorkerKnobs {
            tool_start_to_close: Duration::from_secs(60),
            model_start_to_close: Duration::from_secs(10),
            tool_max_attempts: 5,
            model_max_attempts: None,
            heartbeat: Some(HEARTBEAT),
            blob_root: None,
        },
    );
    let runner = TemporalRunner::new(connect(&addr).await, TemporalRunnerConfig::new(queue));
    let cancel = CancellationToken::new();
    let ctx = RunContext::ephemeral(()).with_cancel(cancel.clone());

    let mut stream = start_stream(&runner, &agent, ctx, "go").await;
    wait_for_file(&probe.entered_path, Duration::from_secs(60)).await;
    let mut events = read_until(&mut stream, is_tool_call).await;
    cancel.cancel();
    events.extend(drain(stream).await);

    wait_for_file(&ended_path, Duration::from_secs(30)).await;
    worker.stop().await;
    let _ = std::fs::remove_file(&ended_path);
    let _ = std::fs::remove_file(&probe.entered_path);

    assert_eq!(run_failed_error(&events), "run cancelled");
    assert_eq!(count(&events, is_tool_call), 1, "{events:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminated_workflow_fails_the_stream() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-terminate-{}", uuid::Uuid::new_v4());
    let workflow_id = format!("helikon-terminate-run-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-terminate-blockonce");
    let (tool, _invocations) = block_once_tool(flag_path.clone());
    let agent = tool_agent("terminated", tool, "second-done");
    let worker = stream_worker(&addr, &queue, &agent, Duration::from_secs(60));
    let mut config = TemporalRunnerConfig::new(queue);
    config.workflow_id = Some(workflow_id.clone());
    let runner = TemporalRunner::new(connect(&addr).await, config);
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());

    let mut stream = start_stream(&runner, &agent, in_session(&session), "first").await;
    wait_for_file(&flag_path, Duration::from_secs(60)).await;
    let mut events = read_until(&mut stream, is_tool_call).await;
    connect(&addr)
        .await
        .get_workflow_handle::<UntypedWorkflow>(&workflow_id)
        .terminate(WorkflowTerminateOptions::default())
        .await
        .expect("terminate the workflow");
    events.extend(drain(stream).await);

    let error = run_failed_error(&events);
    assert!(error.starts_with("temporal workflow failed"), "{error}");
    let stored = session.events(None).await.expect("session");
    assert_eq!(stored.len(), 1, "only the user message: {stored:?}");

    let stream = start_stream(&runner, &agent, in_session(&session), "second").await;
    let events = drain(stream).await;
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);
    assert!(
        matches!(events.last(), Some(AgentEvent::RunCompleted { .. })),
        "{events:?}"
    );
}

/// The polls before the first workflow task must not stop live delivery.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_started_before_the_worker_is_live() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-noworker-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-noworker-blockonce");
    let (tool, invocations) = block_once_tool(flag_path.clone());
    let agent = tool_agent("latecomer", tool, "late-done");
    let config = TemporalRunnerConfig::new(queue.clone())
        .with_live_poll_interval(Duration::from_millis(50), Duration::from_millis(250));
    let runner = TemporalRunner::new(connect(&addr).await, config);

    let mut stream = start_stream(&runner, &agent, RunContext::ephemeral(()), "go").await;
    // No worker runs, so the server holds the first query. The client sends no
    // second query before the first one ends. The short interval gives many
    // polls after the worker starts, during the tool block.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let worker = stream_worker(&addr, &queue, &agent, Duration::from_secs(15));
    wait_for_file(&flag_path, Duration::from_secs(60)).await;
    read_until(&mut stream, is_tool_call).await;
    assert_eq!(invocations.load(Ordering::SeqCst), 1, "the call blocks");

    let rest = drain(stream).await;
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);
    assert!(
        matches!(rest.last(), Some(AgentEvent::RunCompleted { .. })),
        "{rest:?}"
    );
}

/// A user context that fires its token when it drops, as a `DropGuard` does.
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// How a test consumes a run.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Consume {
    Run,
    BufferedStream,
    LiveStream,
    DroppedLiveStream,
}

/// The runner must hold the run context until the end of the run. The context
/// here cancels the run when it drops.
async fn assert_context_lives_until_the_end(consume: Consume) {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-context-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-context-blockonce");
    let (tool, _invocations) = block_once_tool(flag_path.clone());
    let worker_agent = tool_agent("guarded", tool, "kept-done");
    let worker = stream_worker(&addr, &queue, &worker_agent, Duration::from_secs(10));
    let mut config = TemporalRunnerConfig::new(queue);
    if consume == Consume::BufferedStream {
        config = config.without_live_events();
    }
    let runner = TemporalRunner::new(connect(&addr).await, config);
    // The client only needs the name of the agent. Its model never runs.
    let agent = LlmAgent::builder::<CancelOnDrop>()
        .name("guarded")
        .model(scripted_model(None, "unused").0)
        .build();
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let cancel = CancellationToken::new();
    let ctx = RunContext::ephemeral(CancelOnDrop(cancel.clone()))
        .with_cancel(cancel.clone())
        .with_session(Arc::clone(&session));

    let run = tokio::spawn(async move {
        let input = AgentInput::from_user_text("go");
        let config = RunConfig::default();
        if consume == Consume::Run {
            return Some(runner.run(&agent, ctx, input, config).await);
        }
        let mut stream = runner
            .run_streamed(&agent, ctx, input, config)
            .await
            .expect("run_streamed is Ok");
        if consume == Consume::DroppedLiveStream {
            read_until(&mut stream, is_tool_call).await;
            return None;
        }
        Some(stream.collect().await)
    });

    wait_for_file(&flag_path, Duration::from_secs(60)).await;
    assert!(!cancel.is_cancelled(), "the context dropped during the run");
    let result = tokio::time::timeout(Duration::from_secs(120), run)
        .await
        .expect("the run ends in time")
        .expect("the run task does not panic");
    match result {
        Some(result) => assert_eq!(result.expect("the run is Ok").final_output, "kept-done"),
        None => assert!(
            !cancel.is_cancelled(),
            "the context dropped with the stream"
        ),
    }

    let messages = wait_for_reply(&session).await;
    // The runner drops the context after the run.
    tokio::time::timeout(STREAM_STEP, cancel.cancelled())
        .await
        .expect("the runner drops the context");
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);
    assert!(
        matches!(
            messages.last(),
            Some(Item::AssistantMessage { content, .. }) if text_of(content) == "kept-done"
        ),
        "{messages:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_keeps_the_context_until_the_end() {
    assert_context_lives_until_the_end(Consume::Run).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn buffered_stream_keeps_the_context_until_the_end() {
    assert_context_lives_until_the_end(Consume::BufferedStream).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_stream_keeps_the_context_until_the_end() {
    assert_context_lives_until_the_end(Consume::LiveStream).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_stream_keeps_the_context_until_the_end() {
    assert_context_lives_until_the_end(Consume::DroppedLiveStream).await;
}

/// A session that cannot be read or written.
struct UnreadableSession;

#[async_trait]
impl Session for UnreadableSession {
    async fn append(&self, _events: &[SessionEvent]) -> Result<(), SessionError> {
        Err(SessionError::Unavailable)
    }
    async fn events(&self, _since: Option<SequenceId>) -> Result<Vec<SessionEvent>, SessionError> {
        Err(SessionError::Unavailable)
    }
    async fn snapshot(&self) -> Result<ConversationSnapshot, SessionError> {
        Err(SessionError::Unavailable)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_session_read_failure_is_an_outer_error() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-unreadable-{}", uuid::Uuid::new_v4());
    let agent = LlmAgent::builder::<()>()
        .name("unreadable")
        .model(scripted_model(None, "unused").0)
        .build();
    let runner = TemporalRunner::new(connect(&addr).await, TemporalRunnerConfig::new(queue));

    let result = tokio::time::timeout(
        STREAM_STEP,
        runner.run_streamed(
            &agent,
            RunContext::ephemeral(()).with_session(Arc::new(UnreadableSession)),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("run_streamed returns in time");

    match result {
        Err(RunError::Other(error)) => {
            assert!(error.to_string().contains("session"), "{error}");
        }
        Err(other) => panic!("expected RunError::Other, got {other:?}"),
        Ok(_) => panic!("a session read failure must be an outer Err"),
    }
}

/// The first user text of a request.
fn asked(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .find_map(|item| match item {
            Item::UserMessage { content } => Some(text_of(content)),
            _ => None,
        })
        .expect("a request has a user message")
}

/// A `Model` whose tool call and final text contain the user text.
struct InputEchoModel;

#[async_trait]
impl Model for InputEchoModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        let text = asked(&request);
        let has_tool_result = request
            .messages
            .iter()
            .any(|m| matches!(m, Item::ToolResult { .. }));
        let events = if has_tool_result {
            vec![
                Ok(ModelEvent::TokenDelta {
                    text: format!("reply to {text}"),
                }),
                Ok(ModelEvent::Finish {
                    reason: FinishReason::Stop,
                }),
            ]
        } else {
            vec![
                Ok(ModelEvent::ToolCallDelta {
                    call_id: format!("call-{text}"),
                    name: Some("gate".to_owned()),
                    args_delta: serde_json::json!({ "input": text }).to_string(),
                }),
                Ok(ModelEvent::Finish {
                    reason: FinishReason::ToolCalls,
                }),
            ]
        };
        Ok(Box::pin(stream::iter(events)))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// A tool that returns after `release_path` exists.
struct GateTool {
    schema: serde_json::Value,
    release_path: PathBuf,
}

#[async_trait]
impl Tool<()> for GateTool {
    fn name(&self) -> &str {
        "gate"
    }
    fn description(&self) -> &str {
        "returns after the release"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        while !self.release_path.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(ToolOutput::new(serde_json::json!({ "ok": true })))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_streams_do_not_mix() {
    let Some(addr) = gate() else {
        return;
    };
    let queue = format!("helikon-parallel-{}", uuid::Uuid::new_v4());
    let release_path = fresh_temp_path("helikon-parallel-release");
    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("parallel")
            .model(InputEchoModel)
            .tool(GateTool {
                schema: serde_json::json!({ "type": "object" }),
                release_path: release_path.clone(),
            })
            .build(),
    );
    let worker = stream_worker(&addr, &queue, &agent, Duration::from_secs(60));
    let runner = TemporalRunner::new(connect(&addr).await, TemporalRunnerConfig::new(queue));
    let sessions: [Arc<dyn Session>; 2] = [
        Arc::new(MemorySession::new()),
        Arc::new(MemorySession::new()),
    ];

    let mut first = start_stream(&runner, &agent, in_session(&sessions[0]), "alpha").await;
    let mut second = start_stream(&runner, &agent, in_session(&sessions[1]), "beta").await;
    // Both calls arrive live while both tool calls wait.
    let mut first_events = read_until(&mut first, is_tool_call).await;
    let mut second_events = read_until(&mut second, is_tool_call).await;
    touch(&release_path);
    let (first_rest, second_rest) = tokio::join!(drain(first), drain(second));
    first_events.extend(first_rest);
    second_events.extend(second_rest);
    worker.stop().await;
    let _ = std::fs::remove_file(&release_path);

    for (events, session, own, other) in [
        (first_events, &sessions[0], "alpha", "beta"),
        (second_events, &sessions[1], "beta", "alpha"),
    ] {
        assert_eq!(count(&events, is_tool_call), 1, "{events:?}");
        assert_eq!(count(&events, AgentEvent::is_terminal), 1, "{events:?}");
        let events = serde_json::to_string(&events).expect("serialize the events");
        assert!(events.contains(&format!("reply to {own}")), "{events}");
        assert!(!events.contains(other), "{events}");
        let messages = wait_for_reply(session).await;
        let messages = serde_json::to_string(&messages).expect("serialize the messages");
        assert!(messages.contains(&format!("reply to {own}")), "{messages}");
        assert!(!messages.contains(other), "{messages}");
    }
}

// ---------------------------------------------------------------------------
// Server outages (SMA-1125)
// ---------------------------------------------------------------------------

/// A TCP proxy in front of the shared dev server. A test can thus interrupt the
/// connection of the runner, and the server and the worker continue.
///
/// The drop stops the tasks and releases the port.
struct Proxy {
    host: String,
    target: String,
    /// The addresses of `host`, all with the same port.
    addrs: Vec<SocketAddr>,
    /// One task for each address. The task owns its listener and its connections.
    servers: JoinSet<()>,
    frozen: watch::Sender<bool>,
}

impl Proxy {
    /// Listen on a free port and forward each connection to `target`.
    async fn start(target: &str) -> Self {
        Self::start_on("127.0.0.1", target).await
    }

    /// [`Proxy::start`] on each address of `host`.
    async fn start_on(host: &str, target: &str) -> Self {
        let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, 0))
            .await
            .unwrap_or_else(|e| panic!("the host name {host:?} of the proxy does not resolve: {e}"))
            .collect();
        let mut servers = JoinSet::new();
        let frozen = watch::Sender::new(false);
        let mut port = 0;
        for addr in &mut addrs {
            addr.set_port(port);
            let listener = listen(*addr).await;
            *addr = listener.local_addr().expect("a listener has an address");
            port = addr.port();
            servers.spawn(serve(listener, target.to_owned(), frozen.subscribe()));
        }
        Self {
            host: host.to_owned(),
            target: target.to_owned(),
            addrs,
            servers,
            frozen,
        }
    }

    /// The address for a client, `host:port`.
    fn addr(&self) -> String {
        format!("{}:{}", self.host, self.addrs[0].port())
    }

    /// Close all connections and refuse new ones.
    async fn cut(&mut self) {
        self.servers.shutdown().await;
    }

    /// Keep all connections, but stop the data.
    fn freeze(&self) {
        self.frozen.send_replace(true);
    }

    /// End a [`Proxy::cut`] or a [`Proxy::freeze`]. The port does not change.
    async fn restore(&mut self) {
        self.frozen.send_replace(false);
        if self.servers.is_empty() {
            for addr in &self.addrs {
                let listener = listen(*addr).await;
                self.servers.spawn(serve(
                    listener,
                    self.target.clone(),
                    self.frozen.subscribe(),
                ));
            }
        }
    }
}

async fn listen(addr: SocketAddr) -> TcpListener {
    TcpListener::bind(addr)
        .await
        .unwrap_or_else(|e| panic!("the proxy cannot listen on {addr}: {e}"))
}

async fn serve(listener: TcpListener, target: String, frozen: watch::Receiver<bool>) {
    // The connections are not separate tasks. The end of this task thus closes
    // all of them.
    let mut connections = FuturesUnordered::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (client, _) = accepted.expect("the proxy accepts a connection");
                connections.push(forward(client, &target, frozen.clone()));
            }
            Some(()) = connections.next() => {}
        }
    }
}

/// Forward the data in the two directions until one side closes.
async fn forward(mut client: TcpStream, target: &str, frozen: watch::Receiver<bool>) {
    let Ok(mut server) = TcpStream::connect(target).await else {
        return;
    };
    let (client_read, client_write) = client.split();
    let (server_read, server_write) = server.split();
    tokio::select! {
        _ = copy(client_read, server_write, frozen.clone()) => {}
        _ = copy(server_read, client_write, frozen) => {}
    }
}

/// Copy `from` to `to`. A frozen proxy holds the data back.
async fn copy(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    mut frozen: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        let read = from.read(&mut buffer).await?;
        if read == 0 || frozen.wait_for(|frozen| !frozen).await.is_err() {
            return Ok(());
        }
        to.write_all(&buffer[..read]).await?;
    }
}

/// The age of the run at the start of an outage. The SDK hides the outage from a
/// wait that is younger than 10 s.
const OUTAGE_START: Duration = Duration::from_secs(12);

#[derive(Clone, Copy)]
enum Outage {
    /// The server refuses connections for 3 s.
    Cut,
    /// The server is silent for 15 s. The keep-alive of
    /// [`run_survives_a_silent_server`] needs up to 12 s to find this.
    Freeze,
}

impl Outage {
    fn length(self) -> Duration {
        match self {
            Self::Cut => Duration::from_secs(3),
            Self::Freeze => Duration::from_secs(15),
        }
    }

    /// The time of the first tool attempt. The run is thus open during the outage.
    fn tool_time(self) -> Duration {
        OUTAGE_START + self.length() + Duration::from_secs(5)
    }
}

/// Wait for the blocked tool call of a run that started at `run_started`, and
/// then make one outage.
async fn interrupt(proxy: &mut Proxy, outage: Outage, flag_path: &Path, run_started: Instant) {
    wait_for_file(flag_path, Duration::from_secs(60)).await;
    tokio::time::sleep_until(run_started + OUTAGE_START).await;
    match outage {
        Outage::Cut => proxy.cut().await,
        Outage::Freeze => proxy.freeze(),
    }
    tokio::time::sleep(outage.length()).await;
    proxy.restore().await;
}

/// The session must hold the user message, the tool call, its result and `reply`.
async fn assert_full_turn(session: &Arc<dyn Session>, reply: &str) {
    let messages = session.snapshot().await.expect("session snapshot").messages;
    assert!(
        matches!(
            messages.as_slice(),
            [
                Item::UserMessage { .. },
                Item::ToolCall { .. },
                Item::ToolResult { .. },
                Item::AssistantMessage { content, .. },
            ] if text_of(content) == reply
        ),
        "{messages:?}"
    );
}

/// `run` with `client`, which connects through `proxy`, must succeed in spite of
/// `outage`. The worker connects to the server at `addr`. With a `limit`, the
/// workflow still runs when this outage limit is over.
async fn assert_run_survives(
    addr: &str,
    mut proxy: Proxy,
    client: Client,
    outage: Outage,
    limit: Option<Duration>,
) {
    let queue = format!("helikon-outage-{}", uuid::Uuid::new_v4());
    let mut config = TemporalRunnerConfig::new(queue.clone());
    let mut tool_time = outage.tool_time();
    if let Some(limit) = limit {
        config = config.with_outage_limit(limit);
        tool_time += limit;
    }
    let flag_path = fresh_temp_path("helikon-outage-blockonce");
    let (tool, invocations) = block_once_tool(flag_path.clone());
    let agent = tool_agent("outage", tool, "outage-done");
    let worker = stream_worker(addr, &queue, &agent, tool_time);
    let runner = TemporalRunner::new(client, config);
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());

    let run_started = Instant::now();
    let (result, ()) = tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(
            runner.run(
                agent.as_ref(),
                in_session(&session),
                AgentInput::from_user_text("go"),
                RunConfig::default(),
            ),
            interrupt(&mut proxy, outage, &flag_path, run_started),
        )
    })
    .await
    .expect("the run ends in time");
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);

    let run = result.expect("the run is Ok");
    assert_eq!(run.final_output, "outage-done");
    assert_eq!(count(&run.events, is_tool_call), 1, "{:?}", run.events);
    assert_eq!(invocations.load(Ordering::SeqCst), 2);
    assert_full_turn(&session, "outage-done").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_survives_an_outage() {
    let Some(addr) = gate() else {
        return;
    };
    let proxy = Proxy::start(&addr).await;
    let client = connect(&proxy.addr()).await;
    assert_run_survives(&addr, proxy, client, Outage::Cut, None).await;
}

/// The end of the outage must end its clock, also if the workflow still runs. A
/// probe must thus succeed for a running workflow.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_that_outlasts_the_limit_survives_a_short_outage() {
    let Some(addr) = gate() else {
        return;
    };
    let proxy = Proxy::start(&addr).await;
    let client = connect(&proxy.addr()).await;
    let limit = Some(Duration::from_secs(25));
    assert_run_survives(&addr, proxy, client, Outage::Cut, limit).await;
}

/// `temporalio-client` 1.0.0 uses a load-balanced channel for a host name. The
/// `match host` in its `src/dns.rs` excludes only the exact domain `localhost`
/// and IP addresses. The domain `localhost.`, with a final dot, is thus not
/// excluded. After an SDK update, confirm this rule. This test passes also with
/// the other channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_survives_an_outage_through_a_host_name() {
    let Some(addr) = gate() else {
        return;
    };
    let proxy = Proxy::start_on("localhost.", &addr).await;
    let client = connect(&proxy.addr()).await;
    assert_run_survives(&addr, proxy, client, Outage::Cut, None).await;
}

/// The keep-alive of the client finds a server that keeps the connection open but
/// sends no data. The SDK then tries the wait again and hides the outage. This
/// test thus proves the SDK retries of the wait, and not the probe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_survives_a_silent_server() {
    let Some(addr) = gate() else {
        return;
    };
    let proxy = Proxy::start(&addr).await;
    // The server closes a connection that sends more than one ping in 10 s.
    let keep_alive = ClientKeepAliveOptions::builder()
        .interval(Duration::from_secs(11))
        .timeout(Duration::from_secs(1))
        .build();
    let options = ConnectionOptions::new(target_url(&proxy.addr()))
        .keep_alive(Some(keep_alive))
        .build();
    let client = connect_with(options).await;
    assert_run_survives(&addr, proxy, client, Outage::Freeze, None).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_run_survives_an_outage() {
    let Some(addr) = gate() else {
        return;
    };
    let mut proxy = Proxy::start(&addr).await;
    let queue = format!("helikon-streamoutage-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-streamoutage-blockonce");
    let (tool, invocations) = block_once_tool(flag_path.clone());
    let agent = tool_agent("streamoutage", tool, "outage-done");
    let worker = stream_worker(&addr, &queue, &agent, Outage::Cut.tool_time());
    let runner = TemporalRunner::new(
        connect(&proxy.addr()).await,
        TemporalRunnerConfig::new(queue),
    );
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());

    let run_started = Instant::now();
    let stream = start_stream(&runner, &agent, in_session(&session), "go").await;
    let (events, ()) = tokio::join!(
        drain(stream),
        interrupt(&mut proxy, Outage::Cut, &flag_path, run_started),
    );
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);

    assert!(
        matches!(events.last(), Some(AgentEvent::RunCompleted { .. })),
        "{events:?}"
    );
    assert_eq!(count(&events, AgentEvent::is_terminal), 1, "{events:?}");
    assert_eq!(count(&events, is_tool_call), 1, "{events:?}");
    assert_eq!(count(&events, is_tool_output), 1, "{events:?}");
    assert_eq!(invocations.load(Ordering::SeqCst), 2);
    assert_full_turn(&session, "outage-done").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_outage_gives_the_ids_of_a_running_workflow() {
    let Some(addr) = gate() else {
        return;
    };
    let mut proxy = Proxy::start(&addr).await;
    let queue = format!("helikon-longoutage-{}", uuid::Uuid::new_v4());
    let workflow_id = format!("helikon-longoutage-run-{}", uuid::Uuid::new_v4());
    let flag_path = fresh_temp_path("helikon-longoutage-blockonce");
    let (tool, _invocations) = block_once_tool(flag_path.clone());
    let agent = tool_agent("longoutage", tool, "unused");
    // The tool must block until the test describes the workflow.
    let worker = stream_worker(&addr, &queue, &agent, Duration::from_secs(120));
    let mut config = TemporalRunnerConfig::new(queue).with_outage_limit(Duration::from_secs(2));
    config.workflow_id = Some(workflow_id.clone());
    let runner = TemporalRunner::new(connect(&proxy.addr()).await, config);
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());

    let (result, cut_at) = tokio::time::timeout(Duration::from_secs(90), async {
        tokio::join!(
            runner.run(
                agent.as_ref(),
                in_session(&session),
                AgentInput::from_user_text("go"),
                RunConfig::default(),
            ),
            async {
                wait_for_file(&flag_path, Duration::from_secs(60)).await;
                let cut_at = Instant::now();
                proxy.cut().await;
                cut_at
            },
        )
    })
    .await
    .expect("the run ends in time");
    let waited = cut_at.elapsed();
    assert!(waited >= Duration::from_secs(2), "{waited:?}");

    let error = result.expect_err("the outcome is unknown");
    let unknown = RunOutcomeUnknown::from_run_error(&error)
        .unwrap_or_else(|| panic!("expected RunOutcomeUnknown, got {error:?}"));
    assert_eq!(unknown.reason(), OutcomeUnknownReason::LimitReached);
    assert_eq!(unknown.workflow_id(), workflow_id);
    let run_id = unknown.run_id().expect("the error has the run id");

    let direct = connect(&addr).await;
    let info = direct
        .connection()
        .workflow_service()
        .describe_workflow_execution(
            DescribeWorkflowExecutionRequest {
                namespace: "default".to_owned(),
                execution: Some(WorkflowExecution {
                    workflow_id: unknown.workflow_id().to_owned(),
                    run_id: run_id.to_owned(),
                }),
            }
            .into_request(),
        )
        .await
        .expect("describe the workflow")
        .into_inner()
        .workflow_execution_info
        .expect("the description has the workflow info");
    assert_eq!(info.status(), WorkflowExecutionStatus::Running);
    let stored = session.events(None).await.expect("session");
    assert_eq!(stored.len(), 1, "only the user message: {stored:?}");

    direct
        .get_workflow_handle::<UntypedWorkflow>(&workflow_id)
        .terminate(WorkflowTerminateOptions::default())
        .await
        .expect("terminate the workflow");
    worker.stop().await;
    let _ = std::fs::remove_file(&flag_path);
}

// ---------------------------------------------------------------------------
// The claim check (SMA-460)
// ---------------------------------------------------------------------------

/// What one run with a [`BigResultTool`] gave.
struct BigResultRun {
    result: Result<RunResult, RunError>,
    requests: RequestLog,
    tool_calls: u32,
    client: Client,
    workflow_id: String,
}

/// One run whose tool returns [`BIG_RESULT_BYTES`] bytes. With a `blob_root`,
/// the worker and the client each have a claim-check codec on their own store
/// instance. Panics if the run has no end after 90 s.
async fn run_with_big_tool_result(addr: &str, blob_root: Option<&Path>) -> BigResultRun {
    let queue = format!("helikon-bigresult-{}", uuid::Uuid::new_v4());
    let workflow_id = format!("helikon-bigresult-run-{}", uuid::Uuid::new_v4());

    let (model, _model_calls, requests) = scripted_model(Some("bigresult"), "done");
    let calls = Arc::new(AtomicU32::new(0));
    let agent = Arc::new(
        LlmAgent::builder::<()>()
            .name("bigresulter")
            .model(model)
            .tool(BigResultTool {
                schema: serde_json::json!({ "type": "object" }),
                calls: Arc::clone(&calls),
            })
            .build(),
    );

    let worker = start_worker_with(
        addr.to_owned(),
        queue.clone(),
        Arc::clone(&agent),
        WorkerKnobs {
            tool_start_to_close: Duration::from_secs(30),
            model_start_to_close: Duration::from_secs(30),
            tool_max_attempts: 2,
            model_max_attempts: None,
            heartbeat: None,
            blob_root: blob_root.map(Path::to_path_buf),
        },
    );

    let mut config = TemporalRunnerConfig::new(queue);
    config.workflow_id = Some(workflow_id.clone());
    let client = connect_converted(addr, blob_root.map(claim_check_converter)).await;
    let runner = TemporalRunner::new(client.clone(), config);
    let result = tokio::time::timeout(
        Duration::from_secs(90),
        runner.run(
            agent.as_ref(),
            RunContext::ephemeral(()),
            AgentInput::from_user_text("go"),
            RunConfig::default(),
        ),
    )
    .await
    .expect("the run with a large tool result resolves within 90s");

    worker.stop().await;

    BigResultRun {
        result,
        requests,
        tool_calls: calls.load(Ordering::SeqCst),
        client,
        workflow_id,
    }
}

/// The sizes of the files in the 2-character directories of a blob store.
fn blob_sizes(root: &Path) -> Vec<u64> {
    std::fs::read_dir(root)
        .expect("read the blob root")
        .map(|entry| entry.expect("read a blob root entry").path())
        .filter(|path| path.is_dir() && path.file_name().is_some_and(|name| name.len() == 2))
        .flat_map(|dir| std::fs::read_dir(dir).expect("read a blob directory"))
        .map(|entry| {
            let entry = entry.expect("read a blob entry");
            entry.metadata().expect("read the blob metadata").len()
        })
        .collect()
}

/// SMA-460: with the claim check, a tool result above the payload limit of the
/// server goes through the blob store, and the model gets the complete result.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_tool_result_completes_with_the_claim_check() {
    let Some(addr) = gate() else {
        return;
    };
    // Alive until the end of the test, thus after the worker has stopped.
    let blobs = tempfile::tempdir().expect("create the blob root");

    let run = run_with_big_tool_result(&addr, Some(blobs.path())).await;

    let result = run.result.expect("the run completes with the claim check");
    assert_eq!(result.final_output, "done");
    let seen = tool_result_seen(&run.requests);
    // Not `assert_eq!`: it prints the two strings of 3 MB.
    assert!(
        seen == big_result(),
        "the model did not get the complete result: {} bytes, expected {BIG_RESULT_BYTES}",
        seen.len()
    );
    assert_eq!(run.tool_calls, 1, "tool ran once");
    let sizes = blob_sizes(blobs.path());
    assert!(
        sizes.iter().any(|&size| size >= BIG_RESULT_BYTES as u64),
        "the store holds no blob of the size of the tool result: {sizes:?}"
    );
}

/// SMA-460, the control of the test above: without the codec, the same tool
/// result cannot leave the worker.
///
/// The dev server reports its blob size limit (2 MiB) for the namespace. The
/// SDK worker then refuses the activity result before it sends it, and fails
/// the attempt with a retryable `PayloadsTooLarge` failure.
///
/// The exact attempt count and the `PayloadsTooLarge` type depend on the server
/// reporting its payload limits to the worker. The Temporal CLI version that
/// `.github/workflows/integration.yml` pins does this.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_tool_result_fails_without_the_claim_check() {
    let Some(addr) = gate() else {
        return;
    };

    let run = run_with_big_tool_result(&addr, None).await;

    let result = run.result.expect("the run folds the tool failure");
    assert_eq!(result.final_output, "done");
    let seen = tool_result_seen(&run.requests);
    assert!(
        seen.starts_with("tool activity failed:") && !seen.contains(BIG_RESULT_PREFIX),
        "the model did not get a tool failure: {} bytes, starts with {:?}",
        seen.len(),
        seen.chars().take(200).collect::<String>()
    );
    // The failure is retryable, thus the tool uses the two attempts.
    assert_eq!(run.tool_calls, 2);
    assert_eq!(
        last_failure_type_of_activity(&run.client, &run.workflow_id, "invoke_tool")
            .await
            .as_deref(),
        Some("PayloadsTooLarge")
    );
}
