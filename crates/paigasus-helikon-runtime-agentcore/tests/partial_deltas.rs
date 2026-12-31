//! Real `ParallelAgent` and `GraphAgent` runs behind A2A and AG-UI (SMA-1131).
//!
//! Each branch has its own A2A artifact and its own AG-UI items. The tests compare the
//! complete output of each branch, so a text in the wrong branch makes them fail.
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
    HookDecision, HookEvent, HookRegistry, Item, LlmAgent, LoopAgent, Model, ModelCapabilities,
    ModelError, ModelEvent, ModelRequest, ParallelAgent, RunConfig, RunContext, SequentialAgent,
    TokenUsage, Tool, ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_agentcore::AgentCoreServer;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tower::ServiceExt as _;

/// The longest time that one request can take.
const LIMIT: Duration = Duration::from_secs(30);
/// The run timeout of the timeout tests.
const DEADLINE: Duration = Duration::from_millis(200);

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

/// The branches `a` and `b` in one workflow agent.
fn flow_of(
    flow: Flow,
    a: LlmAgent<(), ScriptModel>,
    b: LlmAgent<(), ScriptModel>,
) -> Arc<dyn Agent<()>> {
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

/// One artifact of a task.
#[derive(Debug, Clone, PartialEq)]
struct Artifact {
    id: String,
    name: String,
    text: String,
}

/// The expected artifacts, from their ids and texts. The name is equal to the id.
fn artifacts(expected: &[(&str, &str)]) -> Vec<Artifact> {
    expected
        .iter()
        .map(|(id, text)| Artifact {
            id: (*id).to_owned(),
            name: (*id).to_owned(),
            text: (*text).to_owned(),
        })
        .collect()
}

/// The output of one A2A task.
struct A2aRun {
    /// The artifact id and the text of each `artifact-update` frame.
    updates: Vec<(String, String)>,
    /// The artifacts that a client builds from the frames.
    live: Vec<Artifact>,
    /// The artifacts of the stored task.
    stored: Vec<Artifact>,
    /// The state in the final status frame.
    state: String,
}

impl A2aRun {
    /// Compare all artifacts, in the frames and in the store. `expected` has the ids and
    /// the texts in the order of the store.
    fn check(&self, state: &str, expected: &[(&str, &str)]) {
        assert_eq!(self.state, state);
        assert_eq!(self.stored, artifacts(expected), "the stored artifacts");
        // The store puts the artifact of the run first. The frames have the order in which
        // the texts came.
        let mut live = self.live.clone();
        live.sort_by_key(|artifact| artifact.id != "agent_response");
        assert_eq!(live, self.stored, "the artifacts of the frames");
    }
}

/// The text of an artifact that must have exactly one part.
fn only_text(artifact: &Value) -> &str {
    let parts = artifact["parts"]
        .as_array()
        .expect("the artifact has parts");
    assert_eq!(parts.len(), 1, "{artifact}");
    parts[0]["text"].as_str().expect("the part is a text")
}

fn artifact_of(value: &Value) -> Artifact {
    let field = |name: &str| value[name].as_str().expect("a text field").to_owned();
    Artifact {
        id: field("artifactId"),
        name: field("name"),
        text: only_text(value).to_owned(),
    }
}

/// Build the artifacts as an A2A client does. `append: true` for an artifact that the
/// client does not have is a failure. In one run, `append: false` must come only one
/// time for each artifact, because it removes the text before it.
fn fold_updates(frames: &[Value]) -> Vec<Artifact> {
    let mut artifacts: Vec<Artifact> = Vec::new();
    for frame in frames {
        let new = artifact_of(&frame["artifact"]);
        let append = frame["append"].as_bool().expect("append is a boolean");
        match artifacts.iter_mut().find(|old| old.id == new.id) {
            Some(old) => {
                assert!(append, "a frame replaces the text of its run: {frame}");
                assert_eq!(old.name, new.name, "{frame}");
                old.text.push_str(&new.text);
            }
            None => {
                assert!(!append, "append for an unknown artifact: {frame}");
                artifacts.push(new);
            }
        }
    }
    artifacts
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
    let updates: Vec<Value> = frames
        .iter()
        .filter(|frame| frame["kind"] == "artifact-update")
        .cloned()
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
    let stored = task["result"]["artifacts"]
        .as_array()
        .expect("stored artifacts")
        .iter()
        .map(artifact_of)
        .collect();
    A2aRun {
        live: fold_updates(&updates),
        updates: updates
            .iter()
            .map(|frame| artifact_of(&frame["artifact"]))
            .map(|artifact| (artifact.id, artifact.text))
            .collect(),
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

/// The items of one owner. The owner is the run itself or one invocation of a branch.
#[derive(Debug, Default)]
struct Owner {
    /// The `subagentRunId`. `None` is the run itself.
    tag: Option<String>,
    /// The agents that `helikon.agent_updated` names.
    agents: Vec<String>,
    /// The id and the text of each message, in the order of the first start.
    messages: Vec<(String, String)>,
    /// The tool calls, in the order of the first start.
    calls: Vec<Call>,
    /// The span that is open. An owner has one at a time.
    open: Option<Span>,
}

impl Owner {
    fn has(&self, id: &str) -> bool {
        self.messages.iter().any(|(known, _)| known == id)
            || self.calls.iter().any(|call| call.id == id)
    }

    fn call(&mut self, id: &str) -> &mut Call {
        self.calls
            .iter_mut()
            .find(|call| call.id == id)
            .unwrap_or_else(|| panic!("the owner has no call {id}"))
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

    fn output(&self) -> Output {
        Output {
            agents: self.agents.clone(),
            messages: self.messages.iter().map(|(_, text)| text.clone()).collect(),
            calls: self
                .calls
                .iter()
                .map(|call| (call.id.clone(), call.args.clone(), call.result.clone()))
                .collect(),
        }
    }
}

/// What one owner gives a client.
#[derive(Debug, Default, PartialEq)]
struct Output {
    agents: Vec<String>,
    messages: Vec<String>,
    /// The id, the arguments and the result of each call.
    calls: Vec<(String, String, Option<String>)>,
}

/// The expected output of one owner. Each call has its id, its arguments and its result.
fn output(agents: &[&str], messages: &[&str], calls: &[[&str; 3]]) -> Output {
    let owned = |texts: &[&str]| texts.iter().map(|text| (*text).to_owned()).collect();
    Output {
        agents: owned(agents),
        messages: owned(messages),
        calls: calls
            .iter()
            .map(|[id, args, result]| {
                (
                    (*id).to_owned(),
                    (*args).to_owned(),
                    Some((*result).to_owned()),
                )
            })
            .collect(),
    }
}

/// The state that an AG-UI client builds from the frames. A second start of an id
/// continues the message or the call that has this id. It panics for content outside
/// its span, for a span that starts before the end of another one of its owner, and for
/// an id that has two owners.
#[derive(Debug, Default)]
struct Client {
    /// The owners, in the order of their first frame.
    owners: Vec<Owner>,
    /// Each text delta, in the order of the frames.
    deltas: Vec<String>,
    /// The id of each message and call, in the order of the first start.
    started: Vec<String>,
    /// The type of the last frame.
    last: String,
}

impl Client {
    /// The output of the run itself.
    fn run(&self) -> Output {
        self.owners
            .iter()
            .find(|owner| owner.tag.is_none())
            .map(Owner::output)
            .unwrap_or_default()
    }

    /// The text of each message and the id of each call, over all owners, in the order
    /// of the first start.
    fn items(&self) -> Vec<&str> {
        let text_of = |id: &String| {
            self.owners
                .iter()
                .flat_map(|owner| &owner.messages)
                .find(|(known, _)| known == id)
                .map(|(_, text)| text.as_str())
        };
        self.started
            .iter()
            .map(|id| text_of(id).unwrap_or(id))
            .collect()
    }

    /// The output of each branch, in the order of the first frame.
    fn branches(&self) -> Vec<Output> {
        self.owners
            .iter()
            .filter(|owner| owner.tag.is_some())
            .map(Owner::output)
            .collect()
    }

    /// The owner of `frame`. A new item id must not be an id of another owner.
    fn owner(&mut self, frame: &Value) -> &mut Owner {
        let tag = frame
            .get("subagentRunId")
            .map(|tag| tag.as_str().expect("the tag is a text").to_owned());
        for id in [&frame["messageId"], &frame["toolCallId"]] {
            let Some(id) = id.as_str() else { continue };
            assert!(
                !self.owners.iter().any(|o| o.tag != tag && o.has(id)),
                "{id} has another owner: {frame}"
            );
        }
        let at = match self.owners.iter().position(|owner| owner.tag == tag) {
            Some(at) => at,
            None => {
                self.owners.push(Owner {
                    tag,
                    ..Owner::default()
                });
                self.owners.len() - 1
            }
        };
        &mut self.owners[at]
    }

    fn apply(&mut self, frame: &Value) {
        let field = |name: &str| frame[name].as_str().unwrap_or_default().to_owned();
        self.last = field("type");
        if self.last.starts_with("RUN_") {
            assert!(frame.get("subagentRunId").is_none(), "{frame}");
            return;
        }
        if self.last == "TEXT_MESSAGE_CONTENT" {
            self.deltas.push(field("delta"));
        }
        let item = match self.last.as_str() {
            "TEXT_MESSAGE_START" => Some(field("messageId")),
            "TOOL_CALL_START" => Some(field("toolCallId")),
            _ => None,
        };
        if let Some(id) = item.filter(|id| !self.started.contains(id)) {
            self.started.push(id);
        }
        let owner = self.owner(frame);
        match field("type").as_str() {
            "TEXT_MESSAGE_START" => {
                let id = field("messageId");
                owner.start(Span::Message(id.clone()));
                if !owner.has(&id) {
                    owner.messages.push((id, String::new()));
                }
            }
            "TEXT_MESSAGE_CONTENT" => {
                let id = field("messageId");
                owner.check_open(Span::Message(id.clone()));
                let (_, text) = owner
                    .messages
                    .iter_mut()
                    .find(|(known, _)| *known == id)
                    .unwrap_or_else(|| panic!("content before the start of {id}"));
                text.push_str(&field("delta"));
            }
            "TEXT_MESSAGE_END" => owner.end(Span::Message(field("messageId"))),
            "TOOL_CALL_START" => {
                let id = field("toolCallId");
                owner.start(Span::Call(id.clone()));
                if !owner.has(&id) {
                    owner.calls.push(Call {
                        id,
                        args: String::new(),
                        result: None,
                    });
                }
            }
            "TOOL_CALL_ARGS" => {
                let delta = field("delta");
                owner.check_open(Span::Call(field("toolCallId")));
                owner.call(&field("toolCallId")).args.push_str(&delta);
            }
            "TOOL_CALL_END" => owner.end(Span::Call(field("toolCallId"))),
            "TOOL_CALL_RESULT" => {
                let content = field("content");
                let call = owner.call(&field("toolCallId"));
                assert_eq!(call.result, None, "a second result: {frame}");
                call.result = Some(content);
            }
            "CUSTOM" if frame["name"] == "helikon.agent_updated" => {
                let agent = frame["value"]["agent"].as_str().expect("an agent name");
                owner.agents.push(agent.to_owned());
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
    for owner in &client.owners {
        assert_eq!(owner.open, None, "a span stays open: {owner:?}");
    }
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
    let (a, b) = cut_branches();
    server(flow_of(flow, a, b), config)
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
    // The run has no answer, so there is no artifact of the run itself.
    run.check(
        "failed",
        &[
            (
                "agent_response/b",
                "The account has five entries.The balance is 42.",
            ),
            ("agent_response/a", "a-head"),
        ],
    );
}

async fn check_agui_cut(flow: Flow, cut: Cut) {
    let (server, probe) = cut_server(flow, cut);
    let client = run_cut(cut, &probe, agui(&server)).await;
    assert_eq!(client.last, "RUN_ERROR", "the run must not complete");
    assert_eq!(client.run(), output(&[], &[], &[]));
    // The tool of a_1 never returns, so the flush gives its result.
    let cut_result = "tool call did not complete (run cancelled/timed out)";
    assert_eq!(
        client.branches(),
        [
            output(&["a"], &["a-head"], &[["a_1", "{}", cut_result]]),
            output(
                &["b"],
                &["The account has five entries.", "The balance is 42."],
                &[["b_1", r#"{"q":"abc"}"#, r#"{"entries":5}"#]],
            ),
        ]
    );
    // The order over both branches.
    assert_eq!(
        client.items(),
        [
            "The account has five entries.",
            "b_1",
            "a-head",
            "a_1",
            "The balance is 42.",
        ]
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

/// Two branches in `flow` that stream by turns: `Rent is `, `Food is `, `900.`, `300.`.
fn interleaved_branches(flow: Flow) -> Arc<dyn Agent<()>> {
    let [g1, g2, g3] = [(); 3].map(|()| Arc::new(Notify::new()));
    let a = vec![
        text("Rent is "),
        Step::Notify(g1.clone()),
        Step::Wait(g2.clone()),
        text("900."),
        Step::Notify(g3.clone()),
        finish(FinishReason::Stop),
    ];
    let b = vec![
        Step::Wait(g1),
        text("Food is "),
        Step::Notify(g2),
        Step::Wait(g3),
        text("300."),
        finish(FinishReason::Stop),
    ];
    flow_of(
        flow,
        llm_agent("a", vec![a], Vec::new()),
        llm_agent("b", vec![b], Vec::new()),
    )
}

/// Run `request` to its normal end.
async fn run_to_end<T>(probe: &Probe, request: impl std::future::Future<Output = T>) -> T {
    let output = tokio::time::timeout(LIMIT, request)
        .await
        .expect("the run must end");
    assert!(probe.b_ended.load(Ordering::SeqCst), "b must end");
    output
}

const SUMMARY: &str = r#"{"a":"Rent is 900.","b":"Food is 300."}"#;

#[tokio::test]
async fn one_node_graph_gives_its_answer_in_the_first_a2a_artifact() {
    let (server, probe) = server(one_node_graph(), RunConfig::default());
    let run = run_to_end(&probe, a2a(&server)).await;
    run.check(
        "completed",
        &[
            ("agent_response", "The balance is 42."),
            ("agent_response/b", "The balance is 42."),
        ],
    );
}

#[tokio::test]
async fn one_node_graph_gives_its_text_once_in_agui() {
    let (server, probe) = server(one_node_graph(), RunConfig::default());
    let client = run_to_end(&probe, agui(&server)).await;
    assert_eq!(client.last, "RUN_FINISHED");
    assert_eq!(client.run(), output(&[], &[], &[]));
    assert_eq!(
        client.branches(),
        [output(&["b"], &["The balance is 42."], &[])]
    );
}

#[tokio::test]
async fn parallel_answer_is_in_the_first_a2a_artifact() {
    let (server, probe) = server(two_streaming_branches(), RunConfig::default());
    let run = run_to_end(&probe, a2a(&server)).await;
    run.check(
        "completed",
        &[
            ("agent_response", SUMMARY),
            ("agent_response/a", "Rent is 900."),
            ("agent_response/b", "Food is 300."),
        ],
    );
}

#[tokio::test]
async fn parallel_summary_is_an_agui_message() {
    let (server, probe) = server(two_streaming_branches(), RunConfig::default());
    let client = run_to_end(&probe, agui(&server)).await;
    check_agui_summary(&client);
}

/// The run gives the summary, and each branch gives its own text.
fn check_agui_summary(client: &Client) {
    assert_eq!(client.last, "RUN_FINISHED");
    assert_eq!(client.run(), output(&[], &[SUMMARY], &[]));
    assert_eq!(
        client.branches(),
        [
            output(&["a"], &["Rent is 900."], &[]),
            output(&["b"], &["Food is 300."], &[]),
        ]
    );
}

async fn check_interleaved_branches(flow: Flow) {
    let (a2a_server, probe) = server(interleaved_branches(flow), RunConfig::default());
    let run = run_to_end(&probe, a2a(&a2a_server)).await;
    let updates: Vec<(&str, &str)> = run
        .updates
        .iter()
        .map(|(id, text)| (id.as_str(), text.as_str()))
        .collect();
    assert_eq!(
        updates,
        [
            ("agent_response/a", "Rent is "),
            ("agent_response/b", "Food is "),
            ("agent_response/a", "900."),
            ("agent_response/b", "300."),
            ("agent_response", SUMMARY),
        ]
    );
    run.check(
        "completed",
        &[
            ("agent_response", SUMMARY),
            ("agent_response/a", "Rent is 900."),
            ("agent_response/b", "Food is 300."),
        ],
    );

    let (agui_server, probe) = server(interleaved_branches(flow), RunConfig::default());
    let client = run_to_end(&probe, agui(&agui_server)).await;
    assert_eq!(
        client.deltas,
        ["Rent is ", "Food is ", "900.", "300.", SUMMARY]
    );
    check_agui_summary(&client);
}

#[tokio::test]
async fn interleaved_parallel_branches_keep_their_own_text() {
    check_interleaved_branches(Flow::Parallel).await;
}

#[tokio::test]
async fn interleaved_graph_nodes_keep_their_own_text() {
    check_interleaved_branches(Flow::Graph).await;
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

/// Check the full output of `agent` in both protocols. The run must complete. `branches`
/// has the AG-UI output of each branch, and `own` has the messages of the run itself.
async fn check_answer(
    agent: impl Fn() -> Arc<dyn Agent<()>>,
    artifacts: &[(&str, &str)],
    own: &[&str],
    branches: &[Output],
) {
    let (a2a_server, _) = server(agent(), RunConfig::default());
    let run = tokio::time::timeout(LIMIT, a2a(&a2a_server)).await.unwrap();
    run.check("completed", artifacts);

    let (agui_server, _) = server(agent(), RunConfig::default());
    let client = tokio::time::timeout(LIMIT, agui(&agui_server))
        .await
        .unwrap();
    assert_eq!(client.last, "RUN_FINISHED");
    assert_eq!(client.run(), output(&[], own, &[]));
    assert_eq!(client.branches(), branches);
}

/// The artifacts of a graph with the one node `node` that answers [`ANSWER`].
const NODE_ARTIFACTS: [(&str, &str); 2] =
    [("agent_response", ANSWER), ("agent_response/node", ANSWER)];

#[tokio::test]
async fn a_graph_gives_its_answer_once_after_an_empty_response() {
    let node = output(&["a"], &[ANSWER], &[["a_1", "{}", r#"{"entries":5}"#]]);
    check_answer(graph_of_one_agent, &NODE_ARTIFACTS, &[], &[node]).await;
}

#[tokio::test]
async fn a_graph_of_a_loop_gives_its_answer_once_after_an_empty_response() {
    let node = output(
        &["loop", "writer", "checker"],
        &[ANSWER],
        &[["checker_1", "{}", "accepted"]],
    );
    check_answer(graph_of_a_loop, &NODE_ARTIFACTS, &[], &[node]).await;
}

#[tokio::test]
async fn a_graph_of_a_sequence_gives_its_answer_once_after_an_empty_response() {
    let node = output(
        &["seq", "writer", "saver"],
        &[ANSWER],
        &[["saver_1", "{}", r#"{"entries":5}"#]],
    );
    check_answer(graph_of_a_sequence, &NODE_ARTIFACTS, &[], &[node]).await;
}

#[tokio::test]
async fn a_parallel_summary_after_empty_responses_is_in_the_first_a2a_artifact() {
    check_answer(
        parallel_of_two_agents,
        &[
            ("agent_response", SUMMARY),
            ("agent_response/a", "Rent is 900."),
            ("agent_response/b", "Food is 300."),
        ],
        &[SUMMARY],
        &[
            output(
                &["a"],
                &["Rent is 900."],
                &[["a_1", "{}", r#"{"entries":5}"#]],
            ),
            output(
                &["b"],
                &["Food is 300."],
                &[["b_1", "{}", r#"{"entries":5}"#]],
            ),
        ],
    )
    .await;
}

/// Runs the inner agent and drops its markers, as a custom agent can do.
struct HideMarkers(ParallelAgent<()>);

#[async_trait]
impl Agent<()> for HideMarkers {
    fn name(&self) -> &str {
        self.0.name()
    }
    fn description(&self) -> &str {
        self.0.description()
    }
    async fn run(
        &self,
        ctx: RunContext<()>,
        input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        let events = self.0.run(ctx, input).await?;
        Ok(events
            .filter(|event| {
                let keep = !matches!(event, AgentEvent::BranchChanged { .. });
                async move { keep }
            })
            .boxed())
    }
}

/// A custom agent that sends one message with no text and no `ModelUsage`.
struct EmptyMessage(&'static str);

#[async_trait]
impl Agent<()> for EmptyMessage {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        ""
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        Ok(stream::iter([
            AgentEvent::MessageOutput {
                item: Item::AssistantMessage {
                    content: Vec::new(),
                    agent: Some(self.0.to_owned()),
                },
            },
            AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            },
        ])
        .boxed())
    }
}

/// The answer of a parallel agent goes out also if no branch gave a text. It repeats
/// nothing, so other streamed text and hidden markers do not change this.
#[tokio::test]
async fn a_parallel_answer_with_only_empty_texts_goes_out() {
    const EMPTY: &str = r#"{"a":"","b":""}"#;
    let cases = [false, true].into_iter().flat_map(|hidden| {
        [false, true]
            .into_iter()
            .flat_map(move |streamed| [false, true].map(|custom| (hidden, streamed, custom)))
    });
    for (hidden, streamed, custom) in cases {
        let agent = || -> Arc<dyn Agent<()>> {
            let flow = ["a", "b"]
                .into_iter()
                .fold(ParallelAgent::new("flow", ""), |flow, name| {
                    if custom {
                        return flow.branch(name, EmptyMessage(name));
                    }
                    let turn = vec![finish(FinishReason::Stop)];
                    flow.branch(name, llm_agent(name, vec![turn], Vec::new()))
                });
            let mut seq = SequentialAgent::new("seq", "");
            if streamed {
                seq = seq.then(writer());
            }
            Arc::new(if hidden {
                seq.then(HideMarkers(flow))
            } else {
                seq.then(flow)
            })
        };
        let case = format!("hidden {hidden}, streamed {streamed}, custom {custom}");
        let own: &[&str] = if streamed { &[ANSWER, EMPTY] } else { &[EMPTY] };

        let (agui_server, _) = server(agent(), RunConfig::default());
        let client = tokio::time::timeout(LIMIT, agui(&agui_server))
            .await
            .unwrap();
        assert_eq!(client.last, "RUN_FINISHED", "{case}");
        assert_eq!(client.run().messages, own, "{case}");

        // The harness shows the captured output only for a failure.
        println!("A2A: {case}");
        let (a2a_server, _) = server(agent(), RunConfig::default());
        let run = tokio::time::timeout(LIMIT, a2a(&a2a_server)).await.unwrap();
        run.check("completed", &[("agent_response", &own.concat())]);
    }
}
