//! Real `ParallelAgent` and `GraphAgent` runs behind A2A and AG-UI (SMA-1131).
//!
//! After a cancel or a timeout, the workflow agents yield no more deltas, but they
//! still yield finished messages and tool calls. Each test of a cut run proves that
//! the client gets the full output.
//!
//! In these runs, branch `b` streams a part of its first response. Then branch `a`
//! takes the floor with a tool call that never returns. The other events of `b` wait
//! in a queue, and the cut removes the deltas from that queue. Signals fix this order.
#![cfg(all(feature = "a2a", feature = "ag-ui"))]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use futures_util::stream::{self, BoxStream, StreamExt as _};
use paigasus_helikon_core::{
    Agent, AgentError, AgentEvent, AgentInput, CancellationToken, FinishReason, GraphAgent, Hook,
    HookDecision, HookEvent, HookRegistry, LlmAgent, LoopAgent, Model, ModelCapabilities,
    ModelError, ModelEvent, ModelRequest, ParallelAgent, RunConfig, RunContext, SequentialAgent,
    Tool, ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_agentcore::AgentCoreServer;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tower::ServiceExt as _;

/// The longest time that one request can take.
const LIMIT: Duration = Duration::from_secs(30);
/// The run timeout of the timeout tests.
const DEADLINE: Duration = Duration::from_millis(200);

/// The A2A text of a cut run.
const CUT_ARTIFACT: &str = "The accounta-head has five entries.The balance is 42.";
/// The AG-UI messages of a cut run.
const CUT_MESSAGES: [&str; 3] = [
    "The account has five entries.",
    "a-head",
    "The balance is 42.",
];

// ── Script model and tools ────────────────────────────────────────────────────

/// One step of a model turn.
enum Step {
    /// Yield this event.
    Emit(ModelEvent),
    /// Send this signal.
    Notify(Arc<Notify>),
    /// Wait for this signal.
    Wait(Arc<Notify>),
}

fn text(text: &str) -> Step {
    Step::Emit(ModelEvent::TokenDelta { text: text.into() })
}

fn call(id: &str, name: &str, args: &str) -> Step {
    Step::Emit(ModelEvent::ToolCallDelta {
        call_id: id.into(),
        name: Some(name.into()),
        args_delta: args.into(),
    })
}

fn finish(reason: FinishReason) -> Step {
    Step::Emit(ModelEvent::Finish { reason })
}

/// Runs one list of steps for each `invoke`.
struct ScriptModel {
    turns: Mutex<VecDeque<Vec<Step>>>,
}

#[async_trait]
impl Model for ScriptModel {
    async fn invoke(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        let steps = self
            .turns
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ModelError::Other(anyhow::anyhow!("no more scripted turns")))?;
        Ok(stream::unfold(steps.into_iter(), |mut steps| async move {
            loop {
                match steps.next()? {
                    Step::Emit(event) => return Some((Ok(event), steps)),
                    Step::Notify(signal) => signal.notify_one(),
                    Step::Wait(signal) => signal.notified().await,
                }
            }
        })
        .boxed())
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// The tool `lookup`, which returns at once.
struct Lookup {
    schema: Value,
}

#[async_trait]
impl Tool<()> for Lookup {
    fn name(&self) -> &str {
        "lookup"
    }
    fn description(&self) -> &str {
        "Looks up an account."
    }
    fn schema(&self) -> &Value {
        &self.schema
    }
    async fn invoke(&self, _ctx: &ToolContext<()>, _args: Value) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(json!({"entries": 5})))
    }
}

/// The tool `accept`, which ends a loop.
struct Accept {
    schema: Value,
}

#[async_trait]
impl Tool<()> for Accept {
    fn name(&self) -> &str {
        "accept"
    }
    fn description(&self) -> &str {
        "Accepts the text."
    }
    fn schema(&self) -> &Value {
        &self.schema
    }
    async fn invoke(&self, ctx: &ToolContext<()>, _args: Value) -> Result<ToolOutput, ToolError> {
        ctx.actions().escalate();
        Ok(ToolOutput::new(json!("accepted")))
    }
}

/// The tool `wait`, which sends a signal and then never returns.
struct WaitForever {
    started: Arc<Notify>,
    schema: Value,
}

#[async_trait]
impl Tool<()> for WaitForever {
    fn name(&self) -> &str {
        "wait"
    }
    fn description(&self) -> &str {
        "Never returns."
    }
    fn schema(&self) -> &Value {
        &self.schema
    }
    async fn invoke(&self, _ctx: &ToolContext<()>, _args: Value) -> Result<ToolOutput, ToolError> {
        self.started.notify_one();
        std::future::pending().await
    }
}

fn llm_agent(
    name: &str,
    turns: Vec<Vec<Step>>,
    tools: Vec<Arc<dyn Tool<()>>>,
) -> LlmAgent<(), ScriptModel> {
    let mut builder = LlmAgent::builder::<()>().name(name).model(ScriptModel {
        turns: Mutex::new(turns.into()),
    });
    for tool in tools {
        builder = builder.shared_tool(tool);
    }
    builder.build()
}

/// The branches `a` and `b` of a run that a cancel or a timeout cuts.
fn cut_branches() -> (LlmAgent<(), ScriptModel>, LlmAgent<(), ScriptModel>) {
    let g1 = Arc::new(Notify::new());
    let g2 = Arc::new(Notify::new());
    let schema = json!({"type": "object"});
    let a = llm_agent(
        "a",
        vec![vec![
            Step::Wait(g1.clone()),
            text("a-head"),
            call("a_1", "wait", "{}"),
            finish(FinishReason::ToolCalls),
        ]],
        vec![Arc::new(WaitForever {
            started: g2.clone(),
            schema: schema.clone(),
        })],
    );
    let b = llm_agent(
        "b",
        vec![
            vec![
                text("The account"),
                call("b_1", "lookup", r#"{"q":"ab"#),
                Step::Notify(g1),
                Step::Wait(g2),
                text(" has five entries."),
                Step::Emit(ModelEvent::ToolCallDelta {
                    call_id: "b_1".into(),
                    name: None,
                    args_delta: r#"c"}"#.into(),
                }),
                finish(FinishReason::ToolCalls),
            ],
            vec![text("The balance is 42."), finish(FinishReason::Stop)],
        ],
        vec![Arc::new(Lookup { schema })],
    );
    (a, b)
}

#[derive(Debug, Clone, Copy)]
enum Flow {
    Parallel,
    Graph,
}

/// The two branches of a cut run in one workflow agent.
fn cut_agent(flow: Flow) -> Arc<dyn Agent<()>> {
    let (a, b) = cut_branches();
    match flow {
        Flow::Parallel => Arc::new(ParallelAgent::new("flow", "").branch("a", a).branch("b", b)),
        Flow::Graph => Arc::new(
            GraphAgent::builder()
                .name("flow")
                .node("a", a)
                .node("b", b)
                .build()
                .expect("the graph is valid"),
        ),
    }
}

// ── The observed agent ────────────────────────────────────────────────────────

/// What a test sees of its run.
#[derive(Default)]
struct Probe {
    /// The token of the run.
    token: Mutex<Option<CancellationToken>>,
    /// True after agent `b` ended.
    b_ended: AtomicBool,
    /// The signal that agent `b` ended.
    b_notice: Notify,
}

/// Records the end of agent `b`.
struct OnStopOfB(Arc<Probe>);

#[async_trait]
impl Hook<()> for OnStopOfB {
    async fn on_event(&self, _ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if matches!(event, HookEvent::OnSubagentStop { agent } if agent == "b") {
            self.0.b_ended.store(true, Ordering::SeqCst);
            self.0.b_notice.notify_one();
        }
        HookDecision::Allow
    }
}

/// Runs `inner` with the hook of the probe, and keeps the token of the run.
struct Observed {
    inner: Arc<dyn Agent<()>>,
    probe: Arc<Probe>,
}

#[async_trait]
impl Agent<()> for Observed {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn description(&self) -> &str {
        self.inner.description()
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        *self.probe.token.lock().unwrap() = Some(ctx.cancel().clone());
        let mut hooks = HookRegistry::new();
        hooks.push(Arc::new(OnStopOfB(self.probe.clone())) as Arc<dyn Hook<()>>);
        self.inner.run(ctx.with_hooks(hooks), input).await
    }
}

fn server(agent: Arc<dyn Agent<()>>, config: RunConfig) -> (AgentCoreServer<()>, Arc<Probe>) {
    let probe = Arc::new(Probe::default());
    let server = AgentCoreServer::builder()
        .agent(Arc::new(Observed {
            inner: agent,
            probe: probe.clone(),
        }))
        .with_default_context()
        .run_config(config)
        .build()
        .expect("server builds");
    (server, probe)
}

// ── Requests ──────────────────────────────────────────────────────────────────

/// Send `body` and give the full response body.
async fn post(router: Router, path: &str, body: Value) -> String {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The JSON values of the `data` lines of an SSE body.
fn sse_data(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).expect("a data line is JSON"))
        .collect()
}

/// The output of one A2A task. The texts are those of the artifact `agent_response`, which
/// has the answer of the run. They are empty if the run has no answer.
struct A2aRun {
    /// The joined text of the `artifact-update` frames.
    streamed: String,
    /// The text of the stored artifact.
    stored: String,
    /// The state in the final status frame.
    state: String,
}

/// The text of an artifact that must have exactly one part.
fn only_text(artifact: &Value) -> &str {
    let parts = artifact["parts"]
        .as_array()
        .expect("the artifact has parts");
    assert_eq!(parts.len(), 1, "{artifact}");
    parts[0]["text"].as_str().expect("the part is a text")
}

async fn a2a(server: &AgentCoreServer<()>) -> A2aRun {
    let body = post(
        server.a2a_router(),
        "/",
        json!({"jsonrpc": "2.0", "id": 1, "method": "message/stream", "params": {"message": {
            "role": "user",
            "messageId": "m1",
            "parts": [{"kind": "text", "text": "Show the account."}],
        }}}),
    )
    .await;
    let frames: Vec<Value> = sse_data(&body)
        .into_iter()
        .map(|mut response| response["result"].take())
        .collect();
    let streamed = frames
        .iter()
        .filter(|frame| frame["kind"] == "artifact-update")
        .filter(|frame| frame["artifact"]["artifactId"] == "agent_response")
        .map(|frame| only_text(&frame["artifact"]))
        .collect();
    let last = frames.last().expect("the stream has frames");
    assert_eq!(last["final"], true, "body: {body}");
    let task = post(
        server.a2a_router(),
        "/",
        json!({"jsonrpc": "2.0", "id": 2, "method": "tasks/get",
               "params": {"id": last["taskId"]}}),
    )
    .await;
    let task: Value = serde_json::from_str(&task).unwrap();
    let artifacts = task["result"]["artifacts"]
        .as_array()
        .expect("stored artifacts");
    let stored = artifacts
        .iter()
        .filter(|artifact| artifact["artifactId"] == "agent_response")
        .map(only_text)
        .collect();
    A2aRun {
        streamed,
        stored,
        state: last["status"]["state"].as_str().unwrap().to_owned(),
    }
}

/// A tool call as an AG-UI client holds it.
#[derive(Debug)]
struct Call {
    id: String,
    args: String,
    result: Option<String>,
}

/// The message or the call that is open.
#[derive(Debug, PartialEq)]
enum Span {
    Message(String),
    Call(String),
}

/// The state that an AG-UI client builds from the frames. A second start of an id
/// continues the message or the call that has this id. It panics for content outside
/// its span, and for a span that starts before the end of another one.
#[derive(Debug, Default)]
struct Client {
    /// The id and the text of each message, in the order of the first start.
    messages: Vec<(String, String)>,
    /// The tool calls, in the order of the first start.
    calls: Vec<Call>,
    /// The span that is open. AG-UI permits one at a time.
    open: Option<Span>,
    /// The type of the last frame.
    last: String,
}

impl Client {
    fn texts(&self) -> Vec<&str> {
        self.messages
            .iter()
            .map(|(_, text)| text.as_str())
            .collect()
    }

    fn call(&mut self, id: &str) -> &mut Call {
        self.calls
            .iter_mut()
            .find(|call| call.id == id)
            .unwrap_or_else(|| panic!("no call {id}"))
    }

    fn start(&mut self, span: Span) {
        assert_eq!(self.open, None, "{span:?} starts in an open span");
        self.open = Some(span);
    }

    fn end(&mut self, span: Span) {
        assert_eq!(self.open, Some(span), "the end of a span that is not open");
        self.open = None;
    }

    fn check_open(&self, span: Span) {
        assert_eq!(self.open, Some(span), "content outside its span");
    }

    fn apply(&mut self, frame: &Value) {
        let field = |name: &str| frame[name].as_str().unwrap_or_default().to_owned();
        self.last = field("type");
        match self.last.as_str() {
            "TEXT_MESSAGE_START" => {
                let id = field("messageId");
                self.start(Span::Message(id.clone()));
                if !self.messages.iter().any(|(known, _)| *known == id) {
                    self.messages.push((id, String::new()));
                }
            }
            "TEXT_MESSAGE_CONTENT" => {
                let id = field("messageId");
                self.check_open(Span::Message(id.clone()));
                let (_, text) = self
                    .messages
                    .iter_mut()
                    .find(|(known, _)| *known == id)
                    .unwrap_or_else(|| panic!("content before the start of {id}"));
                text.push_str(&field("delta"));
            }
            "TEXT_MESSAGE_END" => self.end(Span::Message(field("messageId"))),
            "TOOL_CALL_START" => {
                let id = field("toolCallId");
                self.start(Span::Call(id.clone()));
                if !self.calls.iter().any(|call| call.id == id) {
                    self.calls.push(Call {
                        id,
                        args: String::new(),
                        result: None,
                    });
                }
            }
            "TOOL_CALL_ARGS" => {
                let delta = field("delta");
                self.check_open(Span::Call(field("toolCallId")));
                self.call(&field("toolCallId")).args.push_str(&delta);
            }
            "TOOL_CALL_END" => self.end(Span::Call(field("toolCallId"))),
            "TOOL_CALL_RESULT" => {
                let content = field("content");
                self.call(&field("toolCallId")).result = Some(content);
            }
            _ => {}
        }
    }
}

async fn agui(server: &AgentCoreServer<()>) -> Client {
    let body = post(
        server.agui_router(),
        "/invocations",
        json!({"threadId": "t1", "runId": "r1",
               "messages": [{"role": "user", "content": "Show the account."}]}),
    )
    .await;
    let mut client = Client::default();
    for frame in sse_data(&body) {
        client.apply(&frame);
    }
    assert_eq!(client.open, None, "a span stays open");
    client
}

// ── Cuts ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
enum Cut {
    Cancel,
    Timeout,
}

fn cut_server(flow: Flow, cut: Cut) -> (AgentCoreServer<()>, Arc<Probe>) {
    let config = match cut {
        Cut::Cancel => RunConfig::default(),
        Cut::Timeout => RunConfig::default().with_timeout(DEADLINE),
    };
    server(cut_agent(flow), config)
}

/// Wait for `request`. For a cancel, fire the token of the run after `b` ended.
/// A timeout needs no action, because the paused clock reaches the deadline.
async fn run_cut<T>(cut: Cut, probe: &Probe, request: impl std::future::Future<Output = T>) -> T {
    let cancel = async {
        if let Cut::Cancel = cut {
            probe.b_notice.notified().await;
            let token = probe.token.lock().unwrap().clone();
            token.expect("the run started").cancel();
        }
    };
    let (output, ()) = tokio::time::timeout(LIMIT, async { tokio::join!(request, cancel) })
        .await
        .expect("the run must end");
    assert!(
        probe.b_ended.load(Ordering::SeqCst),
        "b must end before the cut"
    );
    output
}

async fn check_a2a_cut(flow: Flow, cut: Cut) {
    let (server, probe) = cut_server(flow, cut);
    let run = run_cut(cut, &probe, a2a(&server)).await;
    assert_eq!(run.state, "failed", "the run must not complete");
    assert_eq!(run.streamed, CUT_ARTIFACT, "the artifact-update frames");
    assert_eq!(run.stored, CUT_ARTIFACT, "the stored artifact");
}

async fn check_agui_cut(flow: Flow, cut: Cut) {
    let (server, probe) = cut_server(flow, cut);
    let mut client = run_cut(cut, &probe, agui(&server)).await;
    assert_eq!(client.last, "RUN_ERROR", "the run must not complete");
    assert_eq!(client.texts(), CUT_MESSAGES, "{client:?}");
    let ids: Vec<&str> = client.calls.iter().map(|call| call.id.as_str()).collect();
    assert_eq!(ids, ["b_1", "a_1"], "{client:?}");
    let call = client.call("b_1");
    let args: Value = serde_json::from_str(&call.args)
        .unwrap_or_else(|e| panic!("the arguments of b_1 do not parse ({e}): {}", call.args));
    assert_eq!(args, json!({"q": "abc"}));
    let result = call.result.as_deref().expect("b_1 must have a result");
    assert!(result.contains("entries"), "{result}");
    // The tool of a_1 never returns, so the flush gives its result.
    let call = client.call("a_1");
    assert_eq!(call.args, "{}");
    assert_eq!(
        call.result.as_deref(),
        Some("tool call did not complete (run cancelled/timed out)")
    );
}

#[tokio::test]
async fn parallel_cancel_completes_the_a2a_artifact() {
    check_a2a_cut(Flow::Parallel, Cut::Cancel).await;
}

#[tokio::test(start_paused = true)]
async fn parallel_timeout_completes_the_a2a_artifact() {
    check_a2a_cut(Flow::Parallel, Cut::Timeout).await;
}

#[tokio::test]
async fn graph_cancel_completes_the_a2a_artifact() {
    check_a2a_cut(Flow::Graph, Cut::Cancel).await;
}

#[tokio::test(start_paused = true)]
async fn graph_timeout_completes_the_a2a_artifact() {
    check_a2a_cut(Flow::Graph, Cut::Timeout).await;
}

#[tokio::test]
async fn parallel_cancel_completes_the_agui_messages_and_calls() {
    check_agui_cut(Flow::Parallel, Cut::Cancel).await;
}

#[tokio::test(start_paused = true)]
async fn parallel_timeout_completes_the_agui_messages_and_calls() {
    check_agui_cut(Flow::Parallel, Cut::Timeout).await;
}

#[tokio::test]
async fn graph_cancel_completes_the_agui_messages_and_calls() {
    check_agui_cut(Flow::Graph, Cut::Cancel).await;
}

#[tokio::test(start_paused = true)]
async fn graph_timeout_completes_the_agui_messages_and_calls() {
    check_agui_cut(Flow::Graph, Cut::Timeout).await;
}

// ── Normal ends ───────────────────────────────────────────────────────────────

/// An agent that streams `head` and then `tail`, after the signal `after`. It sends
/// the signal `then` when its deltas are out.
fn streaming_agent(
    name: &str,
    [head, tail]: [&str; 2],
    after: Option<Arc<Notify>>,
    then: Option<Arc<Notify>>,
) -> LlmAgent<(), ScriptModel> {
    let mut steps: Vec<Step> = after.map(Step::Wait).into_iter().collect();
    steps.extend([text(head), text(tail)]);
    steps.extend(then.map(Step::Notify));
    steps.push(finish(FinishReason::Stop));
    llm_agent(name, vec![steps], Vec::new())
}

/// A `GraphAgent` with the one node `b`.
fn one_node_graph() -> Arc<dyn Agent<()>> {
    let b = streaming_agent("b", ["The balance ", "is 42."], None, None);
    Arc::new(
        GraphAgent::builder()
            .name("flow")
            .node("b", b)
            .build()
            .expect("the graph is valid"),
    )
}

/// A `ParallelAgent` whose branch `b` streams after branch `a`.
fn two_streaming_branches() -> Arc<dyn Agent<()>> {
    let gate = Arc::new(Notify::new());
    let a = streaming_agent("a", ["Rent is ", "900."], None, Some(gate.clone()));
    let b = streaming_agent("b", ["Food is ", "300."], Some(gate), None);
    Arc::new(ParallelAgent::new("flow", "").branch("a", a).branch("b", b))
}

/// Run `request` to its normal end.
async fn run_to_end<T>(probe: &Probe, request: impl std::future::Future<Output = T>) -> T {
    let output = tokio::time::timeout(LIMIT, request)
        .await
        .expect("the run must end");
    assert!(probe.b_ended.load(Ordering::SeqCst), "b must end");
    output
}

#[tokio::test]
async fn one_node_graph_gives_its_text_once_in_a2a() {
    let (server, probe) = server(one_node_graph(), RunConfig::default());
    let run = run_to_end(&probe, a2a(&server)).await;
    assert_eq!(run.state, "completed");
    assert_eq!(run.streamed, "The balance is 42.");
    assert_eq!(run.stored, "The balance is 42.");
}

#[tokio::test]
async fn one_node_graph_gives_its_text_once_in_agui() {
    let (server, probe) = server(one_node_graph(), RunConfig::default());
    let client = run_to_end(&probe, agui(&server)).await;
    assert_eq!(client.last, "RUN_FINISHED");
    assert_eq!(client.texts(), ["The balance is 42."], "{client:?}");
}

#[tokio::test]
async fn parallel_summary_stays_out_of_the_a2a_artifact() {
    let (server, probe) = server(two_streaming_branches(), RunConfig::default());
    let run = run_to_end(&probe, a2a(&server)).await;
    assert_eq!(run.state, "completed");
    assert_eq!(run.streamed, "Rent is 900.Food is 300.");
    assert_eq!(run.stored, "Rent is 900.Food is 300.");
}

#[tokio::test]
async fn parallel_summary_is_an_agui_message() {
    let (server, probe) = server(two_streaming_branches(), RunConfig::default());
    let client = run_to_end(&probe, agui(&server)).await;
    assert_eq!(client.last, "RUN_FINISHED");
    assert_eq!(
        client.texts(),
        [
            "Rent is 900.",
            "Food is 300.",
            r#"{"a":"Rent is 900.","b":"Food is 300."}"#,
        ],
        "{client:?}"
    );
}

// ── Empty model responses ─────────────────────────────────────────────────────

// A model can end its turn with no text and no call. The agent then gives a
// `ModelUsage` and no message, and the next message can be from a workflow agent.

const ANSWER: &str = "The balance is 42.";

/// The steps of [`ANSWER`], before the end of the response.
fn answer_steps() -> Vec<Step> {
    vec![text("The balance "), text("is 42.")]
}

/// An agent that calls `tool` after the steps `first`. Its last response is empty. It
/// sends the signal `then` in this response.
fn agent_with_empty_end(
    name: &str,
    mut first: Vec<Step>,
    tool: Arc<dyn Tool<()>>,
    then: Option<Arc<Notify>>,
) -> LlmAgent<(), ScriptModel> {
    first.extend([
        call(&format!("{name}_1"), tool.name(), "{}"),
        finish(FinishReason::ToolCalls),
    ]);
    let mut last: Vec<Step> = then.map(Step::Notify).into_iter().collect();
    last.push(finish(FinishReason::Stop));
    llm_agent(name, vec![first, last], vec![tool])
}

fn lookup() -> Arc<dyn Tool<()>> {
    Arc::new(Lookup {
        schema: json!({"type": "object"}),
    })
}

/// An agent that streams [`ANSWER`].
fn writer() -> LlmAgent<(), ScriptModel> {
    streaming_agent("writer", ["The balance ", "is 42."], None, None)
}

/// A `GraphAgent` with the one node `node`.
fn graph_of(agent: impl Agent<()> + 'static) -> Arc<dyn Agent<()>> {
    Arc::new(
        GraphAgent::builder()
            .name("flow")
            .node("node", agent)
            .build()
            .expect("the graph is valid"),
    )
}

fn graph_of_one_agent() -> Arc<dyn Agent<()>> {
    graph_of(agent_with_empty_end("a", answer_steps(), lookup(), None))
}

/// The checker calls a tool that ends the loop, and it gives no text.
fn graph_of_a_loop() -> Arc<dyn Agent<()>> {
    let accept = Arc::new(Accept {
        schema: json!({"type": "object"}),
    });
    let checker = agent_with_empty_end("checker", Vec::new(), accept, None);
    graph_of(LoopAgent::new("loop", "", 3).then(writer()).then(checker))
}

/// The saver calls a tool, and it gives no text.
fn graph_of_a_sequence() -> Arc<dyn Agent<()>> {
    let saver = agent_with_empty_end("saver", Vec::new(), lookup(), None);
    graph_of(SequentialAgent::new("seq", "").then(writer()).then(saver))
}

/// Branch `b` streams after the tool round of branch `a`.
fn parallel_of_two_agents() -> Arc<dyn Agent<()>> {
    let gate = Arc::new(Notify::new());
    let a = vec![text("Rent is "), text("900.")];
    let b = vec![Step::Wait(gate.clone()), text("Food is "), text("300.")];
    Arc::new(
        ParallelAgent::new("flow", "")
            .branch("a", agent_with_empty_end("a", a, lookup(), Some(gate)))
            .branch("b", agent_with_empty_end("b", b, lookup(), None)),
    )
}

/// Check the answer of `agent` in both protocols. The run must complete.
async fn check_answer(agent: impl Fn() -> Arc<dyn Agent<()>>, artifact: &str, messages: &[&str]) {
    let (a2a_server, _) = server(agent(), RunConfig::default());
    let run = tokio::time::timeout(LIMIT, a2a(&a2a_server)).await.unwrap();
    assert_eq!(run.state, "completed");
    assert_eq!(run.streamed, artifact, "the artifact-update frames");
    assert_eq!(run.stored, artifact, "the stored artifact");

    let (agui_server, _) = server(agent(), RunConfig::default());
    let client = tokio::time::timeout(LIMIT, agui(&agui_server))
        .await
        .unwrap();
    assert_eq!(client.last, "RUN_FINISHED");
    assert_eq!(client.texts(), messages, "{client:?}");
}

#[tokio::test]
async fn a_graph_gives_its_answer_once_after_an_empty_response() {
    check_answer(graph_of_one_agent, ANSWER, &[ANSWER]).await;
}

#[tokio::test]
async fn a_graph_of_a_loop_gives_its_answer_once_after_an_empty_response() {
    check_answer(graph_of_a_loop, ANSWER, &[ANSWER]).await;
}

#[tokio::test]
async fn a_graph_of_a_sequence_gives_its_answer_once_after_an_empty_response() {
    check_answer(graph_of_a_sequence, ANSWER, &[ANSWER]).await;
}

#[tokio::test]
async fn a_parallel_summary_after_empty_responses_stays_out_of_the_a2a_artifact() {
    check_answer(
        parallel_of_two_agents,
        "Rent is 900.Food is 300.",
        &[
            "Rent is 900.",
            "Food is 300.",
            r#"{"a":"Rent is 900.","b":"Food is 300."}"#,
        ],
    )
    .await;
}
