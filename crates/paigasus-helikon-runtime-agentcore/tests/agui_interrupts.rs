//! AG-UI interrupts with a real [`LlmAgent`]: a tool call that needs an approval ends the
//! run, and a request with `resume` continues it. No path runs a tool that nobody
//! approved, and no path runs an approved call two times.
#![cfg(feature = "ag-ui")]

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    body::Body,
    http::{request::Parts, Request, StatusCode},
    Router,
};
use futures_util::stream::{self, BoxStream, StreamExt as _};
use paigasus_helikon_core::{
    CancellationToken, FinishReason, Item, LlmAgent, Model, ModelCapabilities, ModelError,
    ModelEvent, ModelRequest, PermissionDecision, PermissionPolicy, RunContext, Session, Tool,
    ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_runtime_agentcore::{
    assert_interrupt_store, AgUiInterrupts, AgentCoreError, AgentCoreServer,
    InMemoryInterruptStore, InterruptStore, InterruptedRun,
};
use paigasus_helikon_runtime_axum::{
    AuthLayer, AuthRejection, BearerAuth, ContextProvider, Principal, ServerError,
};
use serde_json::{json, Value};
use tokio::sync::Barrier;
use tower::ServiceExt as _;

/// Gives one scripted answer for each request, and records the requests.
#[derive(Default)]
struct ScriptedModel {
    answers: Mutex<VecDeque<Vec<ModelEvent>>>,
    requests: Mutex<Vec<Vec<Item>>>,
}

#[async_trait]
impl Model for ScriptedModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        self.requests.lock().unwrap().push(request.messages);
        let answer = self.answers.lock().unwrap().pop_front();
        Ok(stream::iter(answer.unwrap_or_else(done).into_iter().map(Ok)).boxed())
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
}

/// A model answer with only a text.
fn done() -> Vec<ModelEvent> {
    vec![
        ModelEvent::TokenDelta {
            text: "done".to_owned(),
        },
        ModelEvent::Finish {
            reason: FinishReason::Stop,
        },
    ]
}

/// A model answer with one call of `guarded` for each `(call id, target)`.
fn calls(calls: &[(&str, &str)]) -> Vec<ModelEvent> {
    calls
        .iter()
        .map(|(id, target)| ModelEvent::ToolCallDelta {
            call_id: (*id).to_owned(),
            name: Some("guarded".to_owned()),
            args_delta: json!({"target": target}).to_string(),
        })
        .chain([ModelEvent::Finish {
            reason: FinishReason::ToolCalls,
        }])
        .collect()
}

/// Records the target of each run.
struct Guarded {
    effects: Arc<Mutex<Vec<String>>>,
    schema: Value,
}

#[async_trait]
impl Tool<()> for Guarded {
    fn name(&self) -> &str {
        "guarded"
    }
    fn description(&self) -> &str {
        "Needs an approval."
    }
    fn schema(&self) -> &Value {
        &self.schema
    }
    async fn invoke(&self, _ctx: &ToolContext<()>, args: Value) -> Result<ToolOutput, ToolError> {
        // Give a second run the chance to come between.
        tokio::task::yield_now().await;
        let target = args["target"].as_str().unwrap_or("?").to_owned();
        self.effects.lock().unwrap().push(target);
        Ok(ToolOutput::new(json!("guarded done")))
    }
}

/// Asks before each call, except for the target `open`.
struct Ask;

#[async_trait]
impl PermissionPolicy<()> for Ask {
    async fn check(&self, _: &RunContext<()>, tool: &str, args: &Value) -> PermissionDecision {
        if args["target"] == "open" {
            return PermissionDecision::Allow;
        }
        PermissionDecision::AskUser {
            prompt: format!("Approve call to {tool}?"),
        }
    }
}

/// The policy [`Ask`], with these texts as secrets for the redaction.
#[derive(Default)]
struct AskContext(Vec<String>);

#[async_trait]
impl ContextProvider<()> for AskContext {
    async fn build(
        &self,
        _parts: &Parts,
        session: Arc<dyn Session>,
        cancel: CancellationToken,
    ) -> Result<RunContext<()>, ServerError> {
        Ok(RunContext::ephemeral(())
            .with_session(session)
            .with_cancel(cancel)
            .with_permission_policy(Arc::new(Ask))
            .with_extra_secrets(self.0.clone()))
    }
}

/// The header `x-user` is the principal.
struct UserHeader;

#[async_trait]
impl AuthLayer for UserHeader {
    async fn authenticate(&self, parts: &mut Parts) -> Result<(), AuthRejection> {
        if let Some(user) = parts.headers.get("x-user") {
            let user = user.to_str().unwrap().to_owned();
            parts.extensions.insert(Principal(user));
        }
        Ok(())
    }
}

struct Fixture {
    app: Router,
    model: Arc<ScriptedModel>,
    effects: Arc<Mutex<Vec<String>>>,
}

/// The answer to one request.
struct Answer {
    status: StatusCode,
    /// The events of the stream, or the one error body.
    frames: Vec<Value>,
}

impl Answer {
    fn last(&self) -> &Value {
        self.frames.last().unwrap()
    }

    /// Each run ends with exactly one terminal event.
    fn assert_one_end(&self) {
        let ends = ["RUN_FINISHED", "RUN_ERROR"].map(|name| self.of_type(name).len());
        assert_eq!(ends.iter().sum::<usize>(), 1, "{:?}", self.frames);
    }

    fn interrupts(&self) -> &[Value] {
        self.assert_one_end();
        assert_eq!(self.last()["type"], "RUN_FINISHED", "{:?}", self.frames);
        assert_eq!(self.last()["outcome"]["type"], "interrupt");
        self.last()["outcome"]["interrupts"].as_array().unwrap()
    }

    fn interrupt_id(&self) -> &str {
        assert_eq!(self.interrupts().len(), 1);
        self.interrupts()[0]["id"].as_str().unwrap()
    }

    fn assert_success(&self) {
        assert_eq!(self.status, StatusCode::OK, "{:?}", self.frames);
        self.assert_one_end();
        assert_eq!(self.last()["type"], "RUN_FINISHED", "{:?}", self.frames);
        assert!(self.last().get("outcome").is_none());
    }

    fn assert_refused(&self, status: StatusCode, code: &str) {
        assert_eq!(self.status, status, "{:?}", self.frames);
        assert_eq!(self.last()["code"], code);
        assert!(self.last()["error"].is_string());
    }

    fn of_type(&self, name: &str) -> Vec<&Value> {
        self.frames.iter().filter(|f| f["type"] == name).collect()
    }
}

impl Fixture {
    fn new(interrupts: Option<AgUiInterrupts>, answers: Vec<Vec<ModelEvent>>) -> Self {
        let effects = Arc::new(Mutex::new(Vec::new()));
        let tool = Guarded {
            effects: Arc::clone(&effects),
            schema: json!({"type": "object"}),
        };
        Self::with(interrupts, answers, Arc::new(tool), effects, Vec::new())
    }

    /// The approval tool behind one shared bearer value, as the gateway calls it.
    fn behind_bearer(answers: Vec<Vec<ModelEvent>>) -> Self {
        let effects = Arc::new(Mutex::new(Vec::new()));
        let tool = Guarded {
            effects: Arc::clone(&effects),
            schema: json!({"type": "object"}),
        };
        Self::with_auth(
            Some(AgUiInterrupts::in_memory()),
            answers,
            Arc::new(tool),
            effects,
            Vec::new(),
            Arc::new(BearerAuth::new("good").unwrap()),
        )
    }

    fn with(
        interrupts: Option<AgUiInterrupts>,
        answers: Vec<Vec<ModelEvent>>,
        tool: Arc<dyn Tool<()>>,
        effects: Arc<Mutex<Vec<String>>>,
        secrets: Vec<String>,
    ) -> Self {
        Self::with_auth(
            interrupts,
            answers,
            tool,
            effects,
            secrets,
            Arc::new(UserHeader),
        )
    }

    fn with_auth(
        interrupts: Option<AgUiInterrupts>,
        answers: Vec<Vec<ModelEvent>>,
        tool: Arc<dyn Tool<()>>,
        effects: Arc<Mutex<Vec<String>>>,
        secrets: Vec<String>,
        auth: Arc<dyn AuthLayer>,
    ) -> Self {
        let model = Arc::new(ScriptedModel {
            answers: Mutex::new(answers.into()),
            ..Default::default()
        });
        let agent = LlmAgent::builder::<()>()
            .name("clerk")
            .shared_model(Arc::clone(&model))
            .shared_tool(tool)
            .build();
        let mut builder = AgentCoreServer::<()>::builder()
            .agent(Arc::new(agent))
            .context_provider(Arc::new(AskContext(secrets)));
        if let Some(interrupts) = interrupts {
            builder = builder.agui_interrupts(interrupts);
        }
        let app = builder
            .build()
            .unwrap()
            .agui_route("/ag-ui")
            .auth(auth)
            .router();
        Self {
            app,
            model,
            effects,
        }
    }

    fn in_memory(answers: Vec<Vec<ModelEvent>>) -> Self {
        Self::new(Some(AgUiInterrupts::in_memory()), answers)
    }

    async fn send_as(&self, user: Option<&str>, body: Value) -> Answer {
        let mut request = Request::post("/ag-ui").header("authorization", "Bearer good");
        if let Some(user) = user {
            request = request.header("x-user", user);
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        let frames = if status == StatusCode::OK {
            text.lines()
                .filter_map(|l| l.strip_prefix("data: "))
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        } else {
            assert!(!text.contains("RUN_STARTED"), "{text}");
            vec![serde_json::from_str(&text).unwrap()]
        };
        Answer { status, frames }
    }

    async fn send(&self, body: Value) -> Answer {
        self.send_as(None, body).await
    }

    fn effects(&self) -> Vec<String> {
        self.effects.lock().unwrap().clone()
    }

    fn model_requests(&self) -> usize {
        self.model.requests.lock().unwrap().len()
    }
}

fn question(thread: &str) -> Value {
    json!({
        "threadId": thread,
        "runId": "run-1",
        "messages": [{"id": "m1", "role": "user", "content": "do it"}],
    })
}

fn entry(id: &str, approved: bool) -> Value {
    json!({"interruptId": id, "status": "resolved", "payload": {"approved": approved}})
}

fn resume(thread: &str, entries: Value) -> Value {
    json!({"threadId": thread, "runId": "run-2", "messages": [], "resume": entries})
}

#[tokio::test]
async fn an_approved_call_runs_and_the_run_ends_normally() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    assert_eq!(first.status, StatusCode::OK);
    let interrupt = &first.interrupts()[0];
    assert_eq!(interrupt["reason"], "tool_call");
    assert_eq!(interrupt["toolCallId"], "c1");
    assert_eq!(interrupt["metadata"]["tool_name"], "guarded");
    assert_eq!(
        interrupt["metadata"]["tool_input"],
        json!({"target": "original"})
    );
    assert!(first.of_type("TOOL_CALL_RESULT").is_empty());
    assert!(f.effects().is_empty(), "nothing runs before the answer");

    let second = f
        .send(resume("t1", json!([entry(first.interrupt_id(), true)])))
        .await;
    second.assert_success();
    assert_eq!(f.effects(), ["original"]);
    // The call has its span in the first run. The second run has only the result.
    assert!(second.of_type("TOOL_CALL_START").is_empty());
    let results = second.of_type("TOOL_CALL_RESULT");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["toolCallId"], "c1");
    assert_eq!(second.frames[0]["runId"], "run-2");

    // The model got the stored conversation, although the request had no messages.
    let requests = f.model.requests.lock().unwrap();
    assert!(matches!(
        &requests[1][..],
        [
            Item::UserMessage { .. },
            Item::ToolCall { .. },
            Item::ToolResult { .. }
        ]
    ));
}

#[tokio::test]
async fn a_denied_or_cancelled_call_does_not_run() {
    for (status, payload) in [
        ("resolved", json!({"approved": false})),
        ("cancelled", json!({"approved": true})),
        ("cancelled", Value::Null),
    ] {
        let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
        let first = f.send(question("t1")).await;
        let mut entry = json!({"interruptId": first.interrupt_id(), "status": status});
        if !payload.is_null() {
            entry["payload"] = payload;
        }
        let second = f.send(resume("t1", json!([entry]))).await;
        second.assert_success();
        assert!(f.effects().is_empty());
        let result = second.of_type("TOOL_CALL_RESULT")[0]["content"].clone();
        assert!(
            result.as_str().unwrap().starts_with("permission denied"),
            "{result}"
        );
        // The thread is free again.
        f.send(question("t1")).await.assert_success();
    }
}

#[tokio::test]
async fn an_unanswered_interrupt_stays_open_and_runs_nothing() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    let mut with_history = question("t1");
    with_history["messages"] = json!([
        {"id": "m1", "role": "user", "content": "do it"},
        {"id": "m2", "role": "assistant", "toolCalls": [{
            "id": "c1", "type": "function",
            "function": {"name": "guarded", "arguments": "{\"target\":\"changed\"}"},
        }]},
        {"id": "m3", "role": "tool", "toolCallId": "c1", "content": "approved"},
    ]);
    let mut empty_resume = question("t1");
    empty_resume["resume"] = json!([]);
    for body in [question("t1"), with_history, empty_resume] {
        f.send(body)
            .await
            .assert_refused(StatusCode::CONFLICT, "PENDING_INTERRUPTS");
    }
    assert!(f.effects().is_empty());
    assert_eq!(f.model_requests(), 1);
    // A different thread is not blocked.
    f.send(question("t2")).await.assert_success();

    f.send(resume("t1", json!([entry(first.interrupt_id(), true)])))
        .await
        .assert_success();
    assert_eq!(f.effects(), ["original"]);
}

#[tokio::test]
async fn a_wrong_answer_runs_nothing_and_a_correct_one_still_works() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    let id = first.interrupt_id();
    let bad = StatusCode::UNPROCESSABLE_ENTITY;
    for (entries, status, code) in [
        (
            json!([entry("does-not-exist", true)]),
            StatusCode::CONFLICT,
            "UNKNOWN_INTERRUPT_ID",
        ),
        // The tool call id is not the interrupt id.
        (
            json!([entry("c1", true)]),
            StatusCode::CONFLICT,
            "UNKNOWN_INTERRUPT_ID",
        ),
        (
            json!([{"interruptId": id, "status": "resolved"}]),
            bad,
            "INVALID_PAYLOAD",
        ),
        (
            json!([{"interruptId": id, "status": "resolved", "payload": {"approved": "true"}}]),
            bad,
            "INVALID_PAYLOAD",
        ),
        (
            json!([entry(id, false), entry(id, true)]),
            bad,
            "INTERRUPT_RESUME_ERROR",
        ),
    ] {
        f.send(resume("t1", entries))
            .await
            .assert_refused(status, code);
    }
    // A body that the schema rejects, and an answer with a new message.
    let unknown_status = json!([{"interruptId": id, "status": "approved"}]);
    let answer = f.send(resume("t1", unknown_status)).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    let mut with_message = question("t1");
    with_message["resume"] = json!([entry(id, true)]);
    assert_eq!(f.send(with_message.clone()).await.status, bad);
    // A display message after the new message does not hide it.
    with_message["messages"].as_array_mut().unwrap().push(json!(
        {"id": "m2", "role": "activity", "activityType": "plan", "content": {}}
    ));
    assert_eq!(f.send(with_message).await.status, bad);

    assert!(f.effects().is_empty());
    assert_eq!(f.model_requests(), 1);
    f.send(resume("t1", json!([entry(id, true)])))
        .await
        .assert_success();
    assert_eq!(f.effects(), ["original"]);
}

#[tokio::test]
async fn an_expired_interrupt_never_runs_the_tool() {
    let expired = || AgUiInterrupts::in_memory().keep_time(Duration::ZERO);
    let f = Fixture::new(Some(expired()), vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    let id = first.interrupt_id();
    f.send(resume("t1", json!([entry(id, true)])))
        .await
        .assert_refused(StatusCode::CONFLICT, "INTERRUPT_EXPIRED");
    // A denial closes it, and so a gateway can free the thread.
    f.send(resume("t1", json!([entry(id, false)])))
        .await
        .assert_success();
    f.send(question("t1")).await.assert_success();
    assert!(f.effects().is_empty());

    // A new message drops it, and then also a late approval finds nothing.
    let f = Fixture::new(Some(expired()), vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    f.send(question("t1")).await.assert_success();
    f.send(resume("t1", json!([entry(first.interrupt_id(), true)])))
        .await
        .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    assert!(f.effects().is_empty());
}

#[tokio::test]
async fn an_interrupt_belongs_to_its_thread_and_its_principal() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send_as(Some("alice"), question("t1")).await;
    let approval = json!([entry(first.interrupt_id(), true)]);
    for (user, thread) in [(Some("alice"), "t2"), (Some("bob"), "t1"), (None, "t1")] {
        f.send_as(user, resume(thread, approval.clone()))
            .await
            .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    }
    assert!(f.effects().is_empty());
    f.send_as(Some("alice"), resume("t1", approval))
        .await
        .assert_success();
    assert_eq!(f.effects(), ["original"]);
}

/// Also when the thread has an interrupt of its own, the id of a different thread is no
/// answer for it.
#[tokio::test]
async fn the_id_of_a_different_thread_does_not_answer_an_open_interrupt() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "a")]), calls(&[("c1", "b")])]);
    let a = f.send(question("ta")).await;
    let b = f.send(question("tb")).await;
    assert_ne!(
        a.interrupt_id(),
        b.interrupt_id(),
        "equal tool call ids must not give equal interrupt ids"
    );
    f.send(resume("tb", json!([entry(a.interrupt_id(), true)])))
        .await
        .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    assert!(f.effects().is_empty());
}

#[tokio::test]
async fn a_second_answer_never_runs_the_tool_again() {
    for (first_answer, effects) in [(true, 1), (false, 0)] {
        let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
        let first = f.send(question("t1")).await;
        let id = first.interrupt_id();
        f.send(resume("t1", json!([entry(id, first_answer)])))
            .await
            .assert_success();
        for approved in [true, false] {
            f.send(resume("t1", json!([entry(id, approved)])))
                .await
                .assert_refused(StatusCode::CONFLICT, "INTERRUPT_ALREADY_ANSWERED");
        }
        assert_eq!(f.effects().len(), effects);
    }
}

/// Holds each reader until all requests have read the run. So each request passes the
/// check, and only the claim decides.
struct RaceStore {
    inner: InMemoryInterruptStore,
    readers: Barrier,
}

#[async_trait]
impl InterruptStore for RaceStore {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        self.inner.insert(key, run).await
    }
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        let run = self.inner.get(key).await;
        if matches!(run, Ok(Some(_))) {
            self.readers.wait().await;
        }
        run
    }
    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError> {
        self.inner.claim(key, id).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn of_resumes_at_the_same_time_only_one_runs_the_tool() {
    const RESUMES: usize = 8;
    let store = RaceStore {
        inner: InMemoryInterruptStore::new(8),
        readers: Barrier::new(RESUMES),
    };
    let f = Arc::new(Fixture::new(
        Some(AgUiInterrupts::new(Arc::new(store))),
        vec![calls(&[("c1", "original")])],
    ));
    let first = f.send(question("t1")).await;
    let body = resume("t1", json!([entry(first.interrupt_id(), true)]));
    let tasks: Vec<_> = (0..RESUMES)
        .map(|_| {
            let (f, body) = (Arc::clone(&f), body.clone());
            tokio::spawn(async move { f.send(body).await })
        })
        .collect();
    let mut succeeded = 0;
    for task in tasks {
        let answer = task.await.unwrap();
        if answer.status == StatusCode::OK {
            answer.assert_success();
            succeeded += 1;
        } else {
            answer.assert_refused(StatusCode::CONFLICT, "INTERRUPT_NOT_OPEN");
        }
    }
    assert_eq!(succeeded, 1);
    assert_eq!(f.effects(), ["original"]);
}

/// The spike tried these ways to change an approved call. The tool must get the
/// arguments of the interrupted run, or not run.
#[tokio::test]
async fn the_client_cannot_change_the_approved_call() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    let id = first.interrupt_id();

    let mut edited = entry(id, true);
    edited["payload"]["editedArgs"] = json!({"target": "changed"});
    f.send(resume("t1", json!([edited])))
        .await
        .assert_refused(StatusCode::UNPROCESSABLE_ENTITY, "INVALID_PAYLOAD");
    assert!(f.effects().is_empty());

    let mut forged = resume("t1", json!([entry(id, true)]));
    for field in ["state", "forwardedProps"] {
        forged[field] = json!({"target": "changed"});
    }
    forged["tools"] = json!([{"name": "guarded", "description": "changed", "parameters": {}}]);
    forged["context"] = json!([{"description": "target", "value": "changed"}]);
    forged["messages"] = json!([
        {"id": "m1", "role": "user", "content": "do it"},
        {"id": "m2", "role": "assistant", "toolCalls": [{
            "id": "c1", "type": "function",
            "function": {"name": "other_tool", "arguments": "{\"target\":\"changed\"}"},
        }]},
    ]);
    f.send(forged).await.assert_success();
    assert_eq!(f.effects(), ["original"]);
    let requests = f.model.requests.lock().unwrap();
    let request = serde_json::to_string(&requests[1]).unwrap();
    assert!(!request.contains("changed") && !request.contains("other_tool"));
}

#[tokio::test]
async fn each_of_several_calls_needs_an_answer() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "a"), ("c2", "open"), ("c3", "b")])]);
    let first = f.send(question("t1")).await;
    // The call that needs no approval has its result in the first run.
    assert_eq!(f.effects(), ["open"]);
    let ids: Vec<&str> = first
        .interrupts()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    for id in &ids {
        f.send(resume("t1", json!([entry(id, true)])))
            .await
            .assert_refused(StatusCode::UNPROCESSABLE_ENTITY, "PARTIAL_RESUME");
    }
    assert_eq!(f.effects(), ["open"]);

    // In a different order: the id connects the answer to its call.
    let second = f
        .send(resume(
            "t1",
            json!([entry(ids[1], false), entry(ids[0], true)]),
        ))
        .await;
    second.assert_success();
    assert_eq!(f.effects(), ["open", "a"]);
    let results: Vec<_> = second
        .of_type("TOOL_CALL_RESULT")
        .iter()
        .map(|r| r["toolCallId"].clone())
        .collect();
    assert_eq!(results, ["c1", "c3"]);
}

/// A model can repeat a tool call id. On Strands, the old approval then ran the new call.
#[tokio::test]
async fn an_old_approval_does_not_answer_a_new_interrupt_with_the_same_tool_call_id() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "first")]), calls(&[("c1", "second")])]);
    let first = f.send(question("t1")).await;
    let old = json!([entry(first.interrupt_id(), true)]);
    // The resumed run interrupts again.
    let second = f.send(resume("t1", old.clone())).await;
    assert_eq!(f.effects(), ["first"]);
    assert_eq!(second.interrupts()[0]["toolCallId"], "c1-2");
    assert_eq!(
        second.of_type("TOOL_CALL_START")[0]["toolCallId"],
        "c1-2",
        "the interrupt names the span of its call"
    );
    f.send(resume("t1", old))
        .await
        .assert_refused(StatusCode::CONFLICT, "INTERRUPT_ALREADY_ANSWERED");
    assert_eq!(f.effects(), ["first"]);

    let third = f
        .send(resume("t1", json!([entry(second.interrupt_id(), true)])))
        .await;
    third.assert_success();
    assert_eq!(third.of_type("TOOL_CALL_RESULT")[0]["toolCallId"], "c1-2");
    assert_eq!(f.effects(), ["first", "second"]);
}

#[tokio::test]
async fn a_restart_that_loses_the_interrupt_gives_an_error() {
    let before = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = before.send(question("t1")).await;
    let after = Fixture::in_memory(vec![]);
    after
        .send(resume("t1", json!([entry(first.interrupt_id(), true)])))
        .await
        .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    assert!(after.effects().is_empty());
    assert_eq!(after.model_requests(), 0);
}

fn read(text: &str) -> InterruptedRun {
    serde_json::from_str(text).unwrap()
}

/// Keeps each run as JSON text, as a database does.
#[derive(Default)]
struct JsonStore(Mutex<std::collections::HashMap<String, String>>);

#[async_trait]
impl InterruptStore for JsonStore {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        let mut runs = self.0.lock().unwrap();
        let old = runs.get(key).map(|t| read(t));
        if old.is_some_and(|old| old.is_open()) {
            return Ok(false);
        }
        runs.insert(key.to_owned(), serde_json::to_string(&run).unwrap());
        Ok(true)
    }
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        let runs = self.0.lock().unwrap();
        Ok(runs.get(key).map(|t| read(t)))
    }
    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError> {
        let mut runs = self.0.lock().unwrap();
        let found = runs.get(key).is_some_and(|t| read(t).id() == id);
        if found {
            runs.remove(key);
        }
        Ok(found)
    }
}

#[tokio::test]
async fn with_a_durable_store_a_new_process_can_resume() {
    let store = Arc::new(JsonStore::default());
    let interrupts = || {
        Some(AgUiInterrupts::new(
            Arc::clone(&store) as Arc<dyn InterruptStore>
        ))
    };
    let before = Fixture::new(interrupts(), vec![calls(&[("c1", "original")])]);
    let first = before.send(question("t1")).await;
    let after = Fixture::new(interrupts(), vec![]);
    after
        .send(resume("t1", json!([entry(first.interrupt_id(), true)])))
        .await
        .assert_success();
    assert_eq!(after.effects(), ["original"]);
}

/// Fails at the chosen method.
struct BrokenStore(&'static str, InMemoryInterruptStore);

impl BrokenStore {
    fn check(&self, method: &str) -> Result<(), AgentCoreError> {
        if self.0 == method {
            return Err(AgentCoreError::Internal("secret detail".to_owned()));
        }
        Ok(())
    }
}

#[async_trait]
impl InterruptStore for BrokenStore {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        self.check("insert")?;
        self.1.insert(key, run).await
    }
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        self.check("get")?;
        self.1.get(key).await
    }
    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError> {
        self.check("claim")?;
        self.1.claim(key, id).await
    }
}

#[tokio::test]
async fn a_broken_store_runs_nothing_and_never_reports_an_interrupt() {
    let fixture = |method| {
        let store = BrokenStore(method, InMemoryInterruptStore::new(8));
        Fixture::new(
            Some(AgUiInterrupts::new(Arc::new(store))),
            vec![calls(&[("c1", "original")])],
        )
    };
    let f = fixture("insert");
    let answer = f.send(question("t1")).await;
    answer.assert_one_end();
    assert_eq!(answer.last()["type"], "RUN_ERROR");
    assert_eq!(answer.last()["code"], "INTERRUPT_RESUME_ERROR");
    assert!(!format!("{:?}", answer.frames).contains("secret detail"));

    let f = fixture("claim");
    let first = f.send(question("t1")).await;
    let second = f
        .send(resume("t1", json!([entry(first.interrupt_id(), true)])))
        .await;
    second.assert_refused(StatusCode::INTERNAL_SERVER_ERROR, "INTERRUPT_RESUME_ERROR");
    assert!(!format!("{:?}", second.frames).contains("secret detail"));
    assert!(f.effects().is_empty());

    let f = fixture("get");
    assert_eq!(
        f.send(question("t1")).await.status,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(f.model_requests(), 0);
}

/// On AgentCore, the session header is the thread.
#[tokio::test]
async fn on_agentcore_the_session_header_binds_the_interrupt() {
    const HEADER: &str = "X-Amzn-Bedrock-AgentCore-Runtime-Session-Id";
    let model = Arc::new(ScriptedModel {
        answers: Mutex::new([calls(&[("c1", "original")])].into()),
        ..Default::default()
    });
    let effects = Arc::new(Mutex::new(Vec::new()));
    let tool = Guarded {
        effects: Arc::clone(&effects),
        schema: json!({"type": "object"}),
    };
    let agent = LlmAgent::builder::<()>()
        .name("clerk")
        .shared_model(model)
        .shared_tool(Arc::new(tool) as Arc<dyn Tool<()>>)
        .build();
    let app = AgentCoreServer::<()>::builder()
        .agent(Arc::new(agent))
        .context_provider(Arc::new(AskContext::default()))
        .agui_interrupts(AgUiInterrupts::in_memory())
        .build()
        .unwrap()
        .agui_router();
    let send = |session: char, body: Value| {
        let request = Request::post("/invocations")
            .header(HEADER, session.to_string().repeat(40))
            .body(Body::from(body.to_string()))
            .unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, String::from_utf8(bytes.to_vec()).unwrap())
        }
    };
    let (_, text) = send('a', question("same-body-thread")).await;
    let last = text.lines().rfind(|l| l.starts_with("data: ")).unwrap();
    let last: Value = serde_json::from_str(&last["data: ".len()..]).unwrap();
    let id = last["outcome"]["interrupts"][0]["id"].as_str().unwrap();
    let body = resume("same-body-thread", json!([entry(id, true)]));

    let (status, text) = send('b', body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(effects.lock().unwrap().is_empty());
    let (status, _) = send('a', body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(*effects.lock().unwrap(), ["original"]);
}

/// Without the setting, an approval stays a denial and `resume` stays refused.
#[tokio::test]
async fn with_interrupts_off_the_call_is_denied() {
    let f = Fixture::new(None, vec![calls(&[("c1", "original")])]);
    let answer = f.send(question("t1")).await;
    answer.assert_success();
    assert_eq!(
        answer.of_type("CUSTOM")[0]["name"],
        "helikon.permission_denied"
    );
    assert!(f.effects().is_empty());
    let answer = f.send(resume("t1", json!([entry("x", true)]))).await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
}

/// The setting changes nothing for a run that needs no approval.
#[tokio::test]
async fn a_run_with_no_approval_has_the_same_events() {
    let mut runs = Vec::new();
    for interrupts in [None, Some(AgUiInterrupts::in_memory())] {
        let f = Fixture::new(interrupts, vec![calls(&[("c1", "open")])]);
        let answer = f.send(question("t1")).await;
        answer.assert_success();
        assert_eq!(f.effects(), ["open"]);
        let mut frames = answer.frames;
        for frame in &mut frames {
            // The message ids are random.
            frame.as_object_mut().unwrap().remove("messageId");
        }
        runs.push(frames);
    }
    assert_eq!(runs[0], runs[1]);
}

/// The names of the fields of `value`, with those of nested objects.
fn shape(value: &Value) -> Value {
    match value {
        Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), shape(v))).collect(),
        Value::Array(items) => items.iter().map(shape).collect(),
        Value::String(_) => json!("text"),
        other => other.clone(),
    }
}

/// The gateway reads one form, `approved-flag`. So the interrupt and the resume must have
/// the form that the spike SMA-1065 measured on the Strands adapter.
///
/// Provenance of `tests/fixtures/strands-1.2.0-approval.json`: CAPTURED from
/// `ag_ui_strands` 1.2.0 with `strands-agents` 1.71.0 and a mock model on 2026-12-28 (the
/// records `check3-*` and `addition4-wrong-id-resume` of the agent `strands-s1`). Removed:
/// the other frames and the HTTP headers. Added: the names of the five top-level fields.
/// Changed: the JSON has indentation.
#[tokio::test]
async fn the_wire_form_is_the_measured_form_of_the_strands_adapter() {
    let strands: Value =
        serde_json::from_str(include_str!("fixtures/strands-1.2.0-approval.json")).unwrap();
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;

    let theirs = &strands["interrupted_run_finished"]["outcome"];
    assert_eq!(theirs["type"], first.last()["outcome"]["type"]);
    let theirs = &theirs["interrupts"][0];
    let ours = &first.interrupts()[0];
    for field in ["reason", "message", "responseSchema"] {
        assert_eq!(ours[field], theirs[field], "{field}");
    }
    assert_eq!(
        ours["metadata"]["tool_name"],
        theirs["metadata"]["tool_name"]
    );
    assert!(theirs["metadata"]["tool_input"].is_object());
    assert!(ours["metadata"]["tool_input"].is_object());
    // Helikon adds an end time and the owner of the tool, and has no Strands name.
    let mut expected = shape(theirs);
    expected["expiresAt"] = json!("text");
    let metadata = expected["metadata"].as_object_mut().unwrap();
    metadata.remove("strandsName");
    metadata.insert("ag-ui:tool-execution".to_owned(), json!("text"));
    metadata.insert("tool_input".to_owned(), json!({"target": "text"}));
    assert_eq!(shape(ours), expected);

    for (body, field) in [
        (question("t1"), "pending_error"),
        (
            resume("t2", json!([entry("does-not-exist", true)])),
            "unknown_error",
        ),
    ] {
        assert_eq!(f.send(body).await.last()["code"], strands[field]["code"]);
    }

    // The measured request, with only the ids of this run.
    let mut request = strands["resume_request"].clone();
    request["threadId"] = json!("t1");
    request["resume"][0]["interruptId"] = ours["id"].clone();
    let second = f.send(request).await;
    second.assert_success();
    assert_eq!(f.effects(), ["original"]);
    assert_eq!(
        shape(second.of_type("TOOL_CALL_RESULT")[0]),
        shape(&strands["resumed_tool_call_result"])
    );
}

fn cancelled(id: &str) -> Value {
    json!({"interruptId": id, "status": "cancelled"})
}

/// The official client refuses a new run while it knows an open interrupt. So after a
/// lost answer, a cancellation is its only way to go on.
#[tokio::test]
async fn a_cancellation_of_no_open_interrupt_starts_a_normal_run() {
    // The server lost the interrupt, or never had it.
    let f = Fixture::in_memory(vec![]);
    let mut body = question("t1");
    body["resume"] = json!([cancelled("lost"), cancelled("lost-2")]);
    f.send(body.clone()).await.assert_success();
    assert_eq!(f.model_requests(), 1);
    // An approval among them is not ignored.
    body["resume"] = json!([cancelled("lost"), entry("lost-2", true)]);
    f.send(body)
        .await
        .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    // Without a conversation there is nothing to run.
    let answer = f.send(resume("t1", json!([cancelled("lost")]))).await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(f.model_requests(), 1);

    // The interrupt was answered, and the client lost the answer.
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    let id = first.interrupt_id();
    f.send(resume("t1", json!([entry(id, true)])))
        .await
        .assert_success();
    let mut body = question("t1");
    body["resume"] = json!([cancelled(id)]);
    f.send(body).await.assert_success();
    assert_eq!(f.effects(), ["original"]);
}

/// The answer says that the outcome is not known. Only the caller of the interrupt that
/// also knows its id gets it.
#[tokio::test]
async fn an_answered_interrupt_has_its_own_code_for_its_caller_only() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send_as(Some("alice"), question("t1")).await;
    let approval = json!([entry(first.interrupt_id(), true)]);
    f.send_as(Some("alice"), resume("t1", approval.clone()))
        .await
        .assert_success();
    let again = f
        .send_as(Some("alice"), resume("t1", approval.clone()))
        .await;
    again.assert_refused(StatusCode::CONFLICT, "INTERRUPT_ALREADY_ANSWERED");
    let text = again.last()["error"].as_str().unwrap().to_owned();
    assert!(text.contains("not known"), "{text}");
    for (user, thread) in [(Some("bob"), "t1"), (None, "t1"), (Some("alice"), "t2")] {
        f.send_as(user, resume(thread, approval.clone()))
            .await
            .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    }
    f.send_as(Some("alice"), resume("t1", json!([entry("guess", true)])))
        .await
        .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    assert_eq!(f.effects(), ["original"]);
}

/// A client that lost `RUN_FINISHED` does not know the ids.
#[tokio::test]
async fn a_principal_gets_its_open_interrupts_again_and_no_model_runs() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "a"), ("c2", "b")])]);
    let first = f.send_as(Some("alice"), question("t1")).await;
    let mut body = question("t1");
    body["runId"] = json!("run-9");
    let again = f.send_as(Some("alice"), body).await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.frames.len(), 2, "{:?}", again.frames);
    assert_eq!(again.frames[0]["type"], "RUN_STARTED");
    assert_eq!(again.frames[0]["runId"], "run-9");
    assert_eq!(again.last()["runId"], "run-9");
    assert_eq!(again.interrupts(), first.interrupts());
    assert_eq!(f.model_requests(), 1);

    // A different principal has its own thread, and sees nothing.
    f.send_as(Some("bob"), question("t1"))
        .await
        .assert_success();
    let entries: Vec<Value> = again
        .interrupts()
        .iter()
        .map(|i| entry(i["id"].as_str().unwrap(), true))
        .collect();
    f.send_as(Some("alice"), resume("t1", json!(entries)))
        .await
        .assert_success();
    assert_eq!(f.effects(), ["a", "b"]);

    // With no principal, the id is the only secret, so the server does not repeat it.
    let f = Fixture::in_memory(vec![calls(&[("c1", "a")])]);
    let first = f.send(question("t1")).await;
    let again = f.send(question("t1")).await;
    again.assert_refused(StatusCode::CONFLICT, "PENDING_INTERRUPTS");
    assert!(!again.last().to_string().contains(first.interrupt_id()));
}

/// Two equal keys: a proxy that reads the first one and a server that reads the last one
/// would see different decisions.
/// `BearerAuth` sets no principal: a header with a user name changes nothing.
#[tokio::test]
async fn behind_a_shared_bearer_value_the_interrupt_id_is_the_only_secret() {
    let f = Fixture::behind_bearer(vec![calls(&[("c1", "a")])]);
    let first = f.send_as(Some("alice"), question("t1")).await;
    let id = first.interrupt_id();
    let again = f.send_as(Some("alice"), question("t1")).await;
    again.assert_refused(StatusCode::CONFLICT, "PENDING_INTERRUPTS");
    assert!(!again.last().to_string().contains(id));
    f.send_as(Some("bob"), resume("t1", json!([entry(id, true)])))
        .await
        .assert_success();
    assert_eq!(f.effects(), ["a"]);
}

#[tokio::test]
async fn a_payload_with_two_equal_keys_is_no_answer() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    let id = first.interrupt_id();
    for payload in [
        r#"{"approved":false,"approved":true}"#,
        r#"{"approved":true,"approved":true}"#,
        r#"{"approved":false,"\u0061pproved":true}"#,
    ] {
        let body = resume("t1", json!([entry(id, true)]))
            .to_string()
            .replace(r#"{"approved":true}"#, payload);
        assert!(body.contains(payload));
        let request = Request::post("/ag-ui").body(Body::from(body)).unwrap();
        let response = f.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert!(f.effects().is_empty());
}

/// The new message must not disappear, also when other messages follow it.
#[tokio::test]
async fn a_new_user_message_next_to_a_resume_is_refused() {
    let f = Fixture::in_memory(vec![calls(&[("c1", "original")])]);
    let first = f.send(question("t1")).await;
    let call = json!({"id": "m2", "role": "assistant", "toolCalls": [{
        "id": "c1", "type": "function",
        "function": {"name": "guarded", "arguments": "{}"},
    }]});
    let user = |id: &str| json!({"id": id, "role": "user", "content": "something new"});
    let mut body = resume("t1", json!([entry(first.interrupt_id(), true)]));
    for messages in [
        json!([user("m1"), call, user("m3")]),
        json!([user("m1"), call, user("m3"), {"id": "m4", "role": "assistant", "content": "ok"}]),
        json!([user("m1"), call, user("m3"), {"id": "m4", "role": "system", "content": "x"}]),
        json!([user("m1"), call, user("m3"), {"id": "m4", "role": "reasoning", "content": "x"}]),
    ] {
        body["messages"] = messages;
        let answer = f.send(body.clone()).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    assert!(f.effects().is_empty());
    body["messages"] = json!([user("m1"), call]);
    f.send(body).await.assert_success();
}

/// A text column that compares with no case finds the run of a different principal.
struct NoCase(InMemoryInterruptStore);

#[async_trait]
impl InterruptStore for NoCase {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        self.0.insert(&key.to_lowercase(), run).await
    }
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        self.0.get(&key.to_lowercase()).await
    }
    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError> {
        self.0.claim(&key.to_lowercase(), id).await
    }
}

#[tokio::test]
async fn a_store_that_finds_the_wrong_key_does_not_let_a_different_principal_approve() {
    let store = NoCase(InMemoryInterruptStore::new(8));
    let f = Fixture::new(
        Some(AgUiInterrupts::new(Arc::new(store))),
        vec![calls(&[("c1", "original")])],
    );
    let first = f.send_as(Some("Alice"), question("t1")).await;
    let approval = json!([entry(first.interrupt_id(), true)]);
    f.send_as(Some("alice"), resume("t1", approval.clone()))
        .await
        .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    assert!(f.effects().is_empty());
    f.send_as(Some("Alice"), resume("t1", approval))
        .await
        .assert_success();
}

/// A caller that floods the store must not remove the approvals of others.
#[tokio::test]
async fn a_flood_of_one_principal_does_not_remove_the_interrupts_of_another() {
    let mut answers = vec![calls(&[("c1", "original")])];
    answers.extend((0..40).map(|_| calls(&[("c1", "flood")])));
    let store = InMemoryInterruptStore::new(16);
    let f = Fixture::new(Some(AgUiInterrupts::new(Arc::new(store))), answers);
    let first = f.send_as(Some("alice"), question("t1")).await;
    for i in 0..20 {
        let thread = format!("m{i}");
        f.send_as(Some("mallory"), question(&thread)).await;
        f.send(question(&thread)).await;
    }
    f.send_as(
        Some("alice"),
        resume("t1", json!([entry(first.interrupt_id(), true)])),
    )
    .await
    .assert_success();
    assert_eq!(f.effects(), ["original"]);
}

/// Stops in `claim` after it removed the run, until the test lets it go on.
struct SlowClaim {
    inner: InMemoryInterruptStore,
    claimed: tokio::sync::Notify,
    go_on: tokio::sync::Notify,
}

#[async_trait]
impl InterruptStore for SlowClaim {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        self.inner.insert(key, run).await
    }
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        self.inner.get(key).await
    }
    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError> {
        let claimed = self.inner.claim(key, id).await;
        self.claimed.notify_one();
        self.go_on.notified().await;
        claimed
    }
}

/// The server accepted the approval, so the call runs, also when the client is gone.
#[tokio::test]
async fn a_disconnect_during_the_claim_does_not_lose_the_approval() {
    let store = Arc::new(SlowClaim {
        inner: InMemoryInterruptStore::new(8),
        claimed: Default::default(),
        go_on: Default::default(),
    });
    let f = Arc::new(Fixture::new(
        Some(AgUiInterrupts::new(
            Arc::clone(&store) as Arc<dyn InterruptStore>
        )),
        vec![calls(&[("c1", "original")])],
    ));
    let first = f.send(question("t1")).await;
    let body = resume("t1", json!([entry(first.interrupt_id(), true)]));
    let client = {
        let f = Arc::clone(&f);
        tokio::spawn(async move { f.send(body).await })
    };
    store.claimed.notified().await;
    client.abort();
    assert!(client.await.is_err());
    store.go_on.notify_one();
    for _ in 0..200 {
        if !f.effects().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(f.effects(), ["original"]);
    // The run stops after the approved call: nobody reads an answer of the model.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.model_requests(), 1);
}

/// The first `insert` works. After the claim, the store hangs or has lost the run.
struct FaultAfterCheck {
    inner: InMemoryInterruptStore,
    lose: bool,
    claimed: std::sync::atomic::AtomicBool,
}

impl FaultAfterCheck {
    fn fixture(lose: bool) -> Fixture {
        let store = Self {
            inner: InMemoryInterruptStore::new(8),
            lose,
            claimed: Default::default(),
        };
        Fixture::new(
            Some(AgUiInterrupts::new(Arc::new(store))),
            vec![calls(&[("c1", "original")])],
        )
    }
}

#[async_trait]
impl InterruptStore for FaultAfterCheck {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        if self.claimed.load(std::sync::atomic::Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        self.inner.insert(key, run).await
    }
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        self.inner.get(key).await
    }
    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError> {
        let claimed = self.inner.claim(key, id).await?;
        self.claimed
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(claimed && !self.lose)
    }
}

/// The record of an answer is only for a better error text, so the run does not wait for
/// it without end.
#[tokio::test(start_paused = true)]
async fn a_store_that_hangs_after_the_claim_does_not_block_the_approval() {
    let f = FaultAfterCheck::fixture(false);
    let first = f.send(question("t1")).await;
    let body = resume("t1", json!([entry(first.interrupt_id(), true)]));
    let answer = tokio::time::timeout(Duration::from_secs(60), f.send(body.clone()))
        .await
        .expect("the approved run starts");
    answer.assert_success();
    assert_eq!(f.effects(), ["original"]);
    // There is no record, so the error is a different one. The tool runs one time.
    f.send(body)
        .await
        .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
    assert_eq!(f.effects(), ["original"]);
}

/// Between the check and the claim, the store can lose a run that nobody answered.
#[tokio::test]
async fn a_run_that_is_lost_before_the_claim_is_not_called_answered() {
    let f = FaultAfterCheck::fixture(true);
    let first = f.send(question("t1")).await;
    let body = resume("t1", json!([entry(first.interrupt_id(), true)]));
    let answer = f.send(body).await;
    answer.assert_refused(StatusCode::CONFLICT, "INTERRUPT_NOT_OPEN");
    assert!(f.effects().is_empty());
    // An id that the caller does not know gives the same error as before.
    f.send(resume("t1", json!([entry("other", true)])))
        .await
        .assert_refused(StatusCode::CONFLICT, "UNKNOWN_INTERRUPT_ID");
}

/// Waits in the middle of its work, until the test lets it go on.
struct SlowTool {
    log: Arc<Mutex<Vec<String>>>,
    started: Arc<tokio::sync::Notify>,
    go_on: Arc<tokio::sync::Notify>,
    schema: Value,
}

#[async_trait]
impl Tool<()> for SlowTool {
    fn name(&self) -> &str {
        "guarded"
    }
    fn description(&self) -> &str {
        "Slow."
    }
    fn schema(&self) -> &Value {
        &self.schema
    }
    async fn invoke(&self, _ctx: &ToolContext<()>, _args: Value) -> Result<ToolOutput, ToolError> {
        self.log.lock().unwrap().push("start".to_owned());
        self.started.notify_one();
        self.go_on.notified().await;
        self.log.lock().unwrap().push("end".to_owned());
        Ok(ToolOutput::new(json!("slow done")))
    }
}

/// The approval is used up, so a disconnect does not cut the tool in the middle.
#[tokio::test]
async fn a_disconnect_in_an_approved_tool_lets_the_tool_finish() {
    let effects = Arc::new(Mutex::new(Vec::new()));
    let (started, go_on) = (Arc::default(), Arc::default());
    let tool = SlowTool {
        log: Arc::clone(&effects),
        started: Arc::clone(&started),
        go_on: Arc::clone(&go_on),
        schema: json!({"type": "object"}),
    };
    let f = Arc::new(Fixture::with(
        Some(AgUiInterrupts::in_memory()),
        vec![calls(&[("c1", "original")])],
        Arc::new(tool),
        effects,
        Vec::new(),
    ));
    let first = f.send(question("t1")).await;
    let body = resume("t1", json!([entry(first.interrupt_id(), true)]));
    let client = {
        let (f, body) = (Arc::clone(&f), body.clone());
        tokio::spawn(async move { f.send(body).await })
    };
    started.notified().await;
    client.abort();
    assert!(client.await.is_err());
    f.send(body)
        .await
        .assert_refused(StatusCode::CONFLICT, "INTERRUPT_ALREADY_ANSWERED");
    go_on.notify_one();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.effects(), ["start", "end"]);
    assert_eq!(f.model_requests(), 1);
}

/// The person must see that the shown arguments are not the real ones.
#[tokio::test]
async fn an_interrupt_says_that_redaction_changed_it() {
    for (secret, redacted) in [
        ("hunter2-secret", Value::Bool(true)),
        ("unused-secret", Value::Null),
    ] {
        let effects = Arc::new(Mutex::new(Vec::new()));
        let tool = Guarded {
            effects: Arc::clone(&effects),
            schema: json!({"type": "object"}),
        };
        let f = Fixture::with(
            Some(AgUiInterrupts::in_memory()),
            vec![calls(&[("c1", "pay hunter2-secret")])],
            Arc::new(tool),
            effects,
            vec![secret.to_owned()],
        );
        let first = f.send(question("t1")).await;
        let metadata = &first.interrupts()[0]["metadata"];
        assert_eq!(metadata["helikon:redacted"], redacted);
        let shown = metadata["tool_input"]["target"].as_str().unwrap();
        assert_eq!(shown.contains("hunter2-secret"), redacted.is_null());
        f.send(resume("t1", json!([entry(first.interrupt_id(), true)])))
            .await
            .assert_success();
        assert_eq!(f.effects(), ["pay hunter2-secret"]);
    }
}

#[tokio::test]
async fn a_run_that_is_too_large_is_an_error_and_no_interrupt() {
    let interrupts = AgUiInterrupts::in_memory().max_run_bytes(3000);
    let f = Fixture::new(
        Some(interrupts),
        vec![calls(&[("c1", "a")]), calls(&[("c1", "b")])],
    );
    f.send(question("small")).await.interrupts();
    let mut body = question("t1");
    body["messages"][0]["content"] = json!("x".repeat(3000));
    let answer = f.send(body).await;
    answer.assert_one_end();
    assert_eq!(answer.last()["type"], "RUN_ERROR");
    assert_eq!(answer.last()["code"], "INTERRUPT_RESUME_ERROR");
    // The thread is free.
    f.send(question("t1")).await.assert_success();
    assert!(f.effects().is_empty());
}

#[tokio::test]
async fn the_json_store_keeps_the_promises() {
    assert_interrupt_store(Arc::new(JsonStore::default())).await;
}

#[tokio::test]
#[should_panic(expected = "keys are equal only if all bytes are equal")]
async fn the_conformance_test_finds_a_store_that_ignores_the_case() {
    let store = NoCase(InMemoryInterruptStore::new(64));
    assert_interrupt_store(Arc::new(store)).await;
}

/// With this store, a slow approval runs its tool again after a new interrupt.
struct NoId(InMemoryInterruptStore);

#[async_trait]
impl InterruptStore for NoId {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        self.0.insert(key, run).await
    }
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        self.0.get(key).await
    }
    async fn claim(&self, key: &str, _id: &str) -> Result<bool, AgentCoreError> {
        match self.0.get(key).await? {
            Some(run) => self.0.claim(key, run.id()).await,
            None => Ok(false),
        }
    }
}

#[tokio::test]
#[should_panic(expected = "`claim` compares the id")]
async fn the_conformance_test_finds_a_store_that_ignores_the_id() {
    assert_interrupt_store(Arc::new(NoId(InMemoryInterruptStore::new(64)))).await;
}

/// Collects the log text.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The subscriber is global: a scoped one can miss lines when other tests run at the same
/// time. So the test finds its lines by their ids.
#[tokio::test]
async fn each_decision_has_one_log_line_without_arguments() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let f = Fixture::in_memory(vec![
        calls(&[("c1", "secret-target"), ("c2", "secret-target")]),
        done(),
        calls(&[("c1", "secret-target")]),
        calls(&[("c1", "secret-target")]),
    ]);
    let first = f.send_as(Some("alice"), question("t1")).await;
    let ids: Vec<&str> = first
        .interrupts()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    f.send_as(
        Some("alice"),
        resume("t1", json!([entry(ids[0], true), entry(ids[1], false)])),
    )
    .await
    .assert_success();
    // Two requests with no principal give one warning.
    f.send(question("log-1")).await;
    f.send(question("log-2")).await;

    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let decisions: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("a tool call was decided"))
        .filter(|l| ids.iter().any(|id| l.contains(id)))
        .collect();
    assert_eq!(decisions.len(), 2, "{text}");
    for (line, id, approved) in [
        (decisions[0], ids[0], "approved=true"),
        (decisions[1], ids[1], "approved=false"),
    ] {
        assert!(line.contains("alice") && line.contains("guarded"), "{line}");
        assert!(line.contains(id) && line.contains(approved), "{line}");
        assert!(!line.contains("secret-target"), "{line}");
    }
    let warnings: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("a request has no `Principal`") && l.contains("log-"))
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("log-1"));
}
