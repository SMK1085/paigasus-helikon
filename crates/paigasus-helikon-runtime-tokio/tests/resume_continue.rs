//! SMA-967 — a run with no new input adds a non-stored "Continue." message
//! when the history ends with an assistant message.

#[path = "common/mod.rs"]
mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::stream;
use paigasus_helikon_core::{
    AgentError, AgentInput, CancellationToken, CompactingSession, ContentPart, FinishReason, Hook,
    HookDecision, HookEvent, Item, LlmAgent, MemorySession, Model, ModelCapabilities, ModelError,
    ModelEvent, ModelRequest, RunConfig, RunContext, RunError, Runner, SequentialAgent, Session,
    SessionEvent, Tool, ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_tokio::TokioRunner;

use common::{run_context_with_session, text_agent, MockModel};

/// Model that records each request's messages and replays one scripted turn.
struct RecordingModel {
    requests: Arc<Mutex<Vec<Vec<Item>>>>,
    scripts: Mutex<VecDeque<Vec<ModelEvent>>>,
}

impl RecordingModel {
    fn new(requests: Arc<Mutex<Vec<Vec<Item>>>>, scripts: Vec<Vec<ModelEvent>>) -> Arc<Self> {
        Arc::new(Self {
            requests,
            scripts: Mutex::new(scripts.into()),
        })
    }

    /// Add scripts after the model was built.
    fn push(&self, script: Vec<ModelEvent>) {
        self.scripts.lock().unwrap().push_back(script);
    }
}

#[async_trait]
impl Model for RecordingModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        self.requests.lock().unwrap().push(request.messages.clone());
        let script = self
            .scripts
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ModelError::Other(anyhow::anyhow!("no more scripted responses")))?;
        Ok(Box::pin(stream::iter(script.into_iter().map(Ok))))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

fn say(text: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::TokenDelta { text: text.into() },
        ModelEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]
}

fn call(id: &str, name: &str) -> Vec<ModelEvent> {
    vec![
        ModelEvent::ToolCallDelta {
            call_id: id.into(),
            name: Some(name.into()),
            args_delta: "{}".into(),
        },
        ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        },
    ]
}

fn content_text(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            ContentPart::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn text(s: &str) -> Vec<ContentPart> {
    vec![ContentPart::Text { text: s.into() }]
}

/// A short label for an item: `u:`, `a:`, `s:` plus the text.
fn label(item: &Item) -> String {
    match item {
        Item::UserMessage { content } => format!("u:{}", content_text(content)),
        Item::AssistantMessage { content, .. } => format!("a:{}", content_text(content)),
        Item::System { content } => format!("s:{}", content_text(content)),
        Item::ToolCall { call_id, name, .. } => format!("call:{call_id}:{name}"),
        Item::ToolResult { call_id, .. } => format!("result:{call_id}"),
        other => format!("other:{other:?}"),
    }
}

fn labels(items: &[Item]) -> Vec<String> {
    items.iter().map(label).collect()
}

/// The recorded request at `index`, as labels.
fn request(requests: &Arc<Mutex<Vec<Vec<Item>>>>, index: usize) -> Vec<String> {
    labels(&requests.lock().unwrap()[index])
}

fn request_count(requests: &Arc<Mutex<Vec<Vec<Item>>>>) -> usize {
    requests.lock().unwrap().len()
}

/// The count of stored user events with the text "Continue.".
async fn stored_continue_count(session: &Arc<dyn Session>) -> usize {
    session
        .events(None)
        .await
        .unwrap()
        .iter()
        .filter(|e| matches!(e, SessionEvent::UserMessage { content, .. } if content_text(content) == "Continue."))
        .count()
}

/// A tool named `known` that does nothing.
struct KnownTool {
    schema: serde_json::Value,
}

impl KnownTool {
    fn new() -> Self {
        Self {
            schema: serde_json::json!({ "type": "object" }),
        }
    }
}

#[async_trait]
impl Tool<()> for KnownTool {
    fn name(&self) -> &str {
        "known"
    }
    fn description(&self) -> &str {
        "does nothing"
    }
    fn schema(&self) -> &serde_json::Value {
        &self.schema
    }
    async fn invoke(
        &self,
        _ctx: &ToolContext<()>,
        _args: serde_json::Value,
    ) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(serde_json::json!({ "ok": true })))
    }
}

fn typed_agent_with_tool(model: Arc<RecordingModel>) -> LlmAgent<(), RecordingModel> {
    LlmAgent::builder::<()>()
        .name("test")
        .shared_model(model)
        .tool(KnownTool::new())
        .output_type::<String>()
        .build()
}

fn tool_agent(model: Arc<RecordingModel>) -> LlmAgent<(), RecordingModel> {
    LlmAgent::builder::<()>()
        .name("test")
        .shared_model(model)
        .tool(KnownTool::new())
        .build()
}

async fn seed(session: &Arc<dyn Session>, events: Vec<SessionEvent>) {
    session.append(&events).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_after_failed_finalizing_call_ends_with_continue() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(requests.clone(), vec![say("The balance is 5.")]);
    let agent = typed_agent_with_tool(model.clone());

    let first = TokioRunner
        .run(
            &agent,
            run_context_with_session(session.clone()),
            AgentInput::from_user_text("balance?"),
            RunConfig::default(),
        )
        .await;
    assert!(first.is_err(), "the finalizing call must fail: {first:?}");

    model.push(say("ok"));
    model.push(say("\"5\""));
    let resumed = TokioRunner
        .resume(
            &agent,
            run_context_with_session(session.clone()),
            RunConfig::default(),
        )
        .await;
    assert!(resumed.is_ok(), "resume: {resumed:?}");

    assert_eq!(
        request(&requests, 2),
        ["u:balance?", "a:The balance is 5.", "u:Continue."]
    );
    let last = request(&requests, 3).pop().unwrap();
    assert!(
        last.starts_with("u:Give your final answer as a JSON value"),
        "{last}"
    );
    assert_eq!(stored_continue_count(&session).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resume_streamed_after_failed_finalizing_call_ends_with_continue() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(requests.clone(), vec![say("The balance is 5.")]);
    let agent = typed_agent_with_tool(model.clone());

    let first = TokioRunner
        .run(
            &agent,
            run_context_with_session(session.clone()),
            AgentInput::from_user_text("balance?"),
            RunConfig::default(),
        )
        .await;
    assert!(first.is_err(), "the finalizing call must fail: {first:?}");

    model.push(say("ok"));
    model.push(say("\"5\""));
    let handle = TokioRunner
        .resume_streamed(
            &agent,
            run_context_with_session(session.clone()),
            RunConfig::default(),
        )
        .await
        .expect("resume_streamed starts");
    let resumed = handle.collect().await;
    assert!(resumed.is_ok(), "resume: {resumed:?}");

    assert_eq!(
        request(&requests, 2),
        ["u:balance?", "a:The balance is 5.", "u:Continue."]
    );
    let last = request(&requests, 3).pop().unwrap();
    assert!(
        last.starts_with("u:Give your final answer as a JSON value"),
        "{last}"
    );
    assert_eq!(stored_continue_count(&session).await, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn output_type_without_tools_finalizes_with_continue() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    seed(
        &session,
        vec![
            SessionEvent::user_message(text("q")),
            SessionEvent::assistant_message(text("a"), "test"),
        ],
    )
    .await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(requests.clone(), vec![say("\"x\"")]);
    let agent = LlmAgent::builder::<()>()
        .name("test")
        .shared_model(model)
        .output_type::<String>()
        .build();

    let result = TokioRunner
        .resume(
            &agent,
            run_context_with_session(session.clone()),
            RunConfig::default(),
        )
        .await;
    assert!(result.is_ok(), "resume: {result:?}");

    assert_eq!(request_count(&requests), 1);
    assert_eq!(request(&requests, 0), ["u:q", "a:a", "u:Continue."]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_resume_adds_one_message_and_stores_none() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(
        requests.clone(),
        vec![say("first"), say("second"), say("third")],
    );
    let agent = text_agent(model, Vec::new());

    TokioRunner
        .run(
            &agent,
            run_context_with_session(session.clone()),
            AgentInput::from_user_text("hello"),
            RunConfig::default(),
        )
        .await
        .unwrap();
    for _ in 0..2 {
        TokioRunner
            .resume(
                &agent,
                run_context_with_session(session.clone()),
                RunConfig::default(),
            )
            .await
            .unwrap();
    }

    assert_eq!(
        request(&requests, 2),
        ["u:hello", "a:first", "a:second", "u:Continue."]
    );
    let events = session.events(None).await.unwrap();
    let users = events
        .iter()
        .filter(|e| matches!(e, SessionEvent::UserMessage { .. }))
        .count();
    let assistants = events
        .iter()
        .filter(|e| matches!(e, SessionEvent::AssistantMessage { .. }))
        .count();
    assert_eq!((users, assistants), (1, 3), "{events:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_with_prefill_input_is_unchanged() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(requests.clone(), vec![say("done")]);
    let agent = text_agent(model, Vec::new());
    let mut input = AgentInput::new();
    input.messages = vec![
        Item::UserMessage { content: text("q") },
        Item::AssistantMessage {
            content: text("pre"),
            agent: None,
        },
    ];

    TokioRunner
        .run(
            &agent,
            run_context_with_session(session.clone()),
            input,
            RunConfig::default(),
        )
        .await
        .unwrap();

    assert_eq!(request(&requests, 0), ["u:q", "a:pre"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn compacted_history_ends_with_continue() {
    let session: Arc<dyn Session> = Arc::new(
        CompactingSession::builder(
            MemorySession::new(),
            MockModel::with_scripts(vec![say("summary"), say("summary"), say("summary")]),
        )
        .threshold(1)
        .build()
        .unwrap(),
    );
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(requests.clone(), vec![say("first"), say("second")]);
    let agent = text_agent(model, Vec::new());

    TokioRunner
        .run(
            &agent,
            run_context_with_session(session.clone()),
            AgentInput::from_user_text("hello"),
            RunConfig::default(),
        )
        .await
        .unwrap();
    TokioRunner
        .resume(
            &agent,
            run_context_with_session(session.clone()),
            RunConfig::default(),
        )
        .await
        .unwrap();

    let resume_request = request(&requests, 1);
    let (last, before) = resume_request.split_last().unwrap();
    assert_eq!(last, "u:Continue.");
    assert!(
        before.iter().any(|l| l == "s:summary"),
        "the request must hold the summary: {resume_request:?}"
    );
    assert!(
        before.iter().all(|l| l.starts_with("s:")),
        "only System items before the last item: {resume_request:?}"
    );
}

/// Injects a system message at the start of the run.
struct NoteOnRunStart;

#[async_trait]
impl Hook<()> for NoteOnRunStart {
    async fn on_event(&self, _: &RunContext<()>, event: &HookEvent) -> HookDecision {
        match event {
            HookEvent::OnRunStart => HookDecision::InjectSystemMessage {
                text: "note".into(),
            },
            _ => HookDecision::Allow,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_run_start_injection_comes_after_continue() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    seed(
        &session,
        vec![
            SessionEvent::user_message(text("q")),
            SessionEvent::assistant_message(text("a"), "test"),
        ],
    )
    .await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(requests.clone(), vec![say("done")]);
    let agent = LlmAgent::builder::<()>()
        .name("test")
        .shared_model(model)
        .hook(NoteOnRunStart)
        .build();

    TokioRunner
        .resume(
            &agent,
            run_context_with_session(session.clone()),
            RunConfig::default(),
        )
        .await
        .unwrap();

    let req = request(&requests, 0);
    assert_eq!(
        req[req.len() - 3..],
        ["a:a", "u:Continue.", "s:note"],
        "{req:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sequential_children_get_continue() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    seed(
        &session,
        vec![
            SessionEvent::user_message(text("q")),
            SessionEvent::assistant_message(text("a"), "test"),
        ],
    )
    .await;
    let requests_a = Arc::new(Mutex::new(Vec::new()));
    let requests_b = Arc::new(Mutex::new(Vec::new()));
    let agent_a = text_agent(
        RecordingModel::new(requests_a.clone(), vec![say("from a")]),
        Vec::new(),
    );
    let agent_b = text_agent(
        RecordingModel::new(requests_b.clone(), vec![say("from b")]),
        Vec::new(),
    );
    let seq = SequentialAgent::new("seq", "d").then(agent_a).then(agent_b);

    let result = TokioRunner
        .resume(
            &seq,
            run_context_with_session(session.clone()),
            RunConfig::default(),
        )
        .await;
    assert!(result.is_ok(), "resume: {result:?}");

    assert_eq!(request(&requests_a, 0).last().unwrap(), "u:Continue.");
    assert_eq!(request(&requests_b, 0).last().unwrap(), "u:Continue.");
}

fn unknown_tool_history() -> Vec<SessionEvent> {
    vec![
        SessionEvent::user_message(text("q")),
        SessionEvent::tool_called("c1", "nope", serde_json::json!({})),
        SessionEvent::tool_returned("c1", text("unknown tool: nope")),
        SessionEvent::tool_called("c2", "nope", serde_json::json!({})),
        SessionEvent::tool_returned("c2", text("unknown tool: nope")),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_count_continues_after_tool_result() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    seed(&session, unknown_tool_history()).await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(requests, vec![call("c3", "nope")]);
    let agent = tool_agent(model);

    let result = TokioRunner
        .resume(
            &agent,
            run_context_with_session(session.clone()),
            RunConfig::default(),
        )
        .await;

    assert!(
        matches!(
            &result,
            Err(RunError::Agent(AgentError::UnknownToolCallsRepeated {
                turns: 3,
                ..
            }))
        ),
        "{result:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_count_restarts_after_assistant_message() {
    let session: Arc<dyn Session> = Arc::new(MemorySession::new());
    let mut history = unknown_tool_history();
    history.push(SessionEvent::assistant_message(text("text"), "test"));
    seed(&session, history).await;
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = RecordingModel::new(requests, vec![call("c3", "nope"), say("done")]);
    let agent = tool_agent(model);

    let result = TokioRunner
        .resume(
            &agent,
            run_context_with_session(session.clone()),
            RunConfig::default(),
        )
        .await;

    assert!(result.is_ok(), "{result:?}");
}
