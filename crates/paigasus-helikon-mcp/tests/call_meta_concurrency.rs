//! Runs at the same time in one process: each run sends its own `_meta` value.
//!
//! Each run is a real `LlmAgent` run with its own user context. All runs share
//! one model, one `McpServerHandle` and one set of tools. The stub server holds
//! each call until one call of every run is in flight, so the calls overlap.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use paigasus_helikon_core::{
    Agent, AgentEvent, AgentInput, CancellationToken, ContentPart, FinishReason, Instructions,
    Item, LlmAgent, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest, ModelSettings,
    RunConfig, RunContext, Tool, ToolContext,
};
use paigasus_helikon_mcp::{McpConnectOptions, McpServerHandle};
use rmcp::handler::server::ServerHandler;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, JsonObject,
    ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServiceExt};
use tokio::sync::Barrier;

const KEY: &str = "io.paigasus/delegation";
const RUNS: usize = 100;
const CALLS_PER_RUN: usize = 5;

/// The user context of one run.
struct RunData {
    delegation: String,
}

/// The `run` argument and the `_meta` value of one call, as the server got them.
type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

#[derive(Clone)]
struct StubServer {
    seen: Seen,
    in_flight: Arc<Barrier>,
}

impl ServerHandler for StubServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let schema = serde_json::json!({"type": "object"});
        let tool = rmcp::model::Tool::new(
            "record",
            "Record the call",
            Arc::new(schema.as_object().cloned().unwrap_or_default()),
        )
        // Read-only, so the agent runs it with no approval.
        .with_annotations(ToolAnnotations::new().read_only(true));
        Ok(ListToolsResult {
            tools: vec![tool],
            ..Default::default()
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let run = request
            .arguments
            .as_ref()
            .and_then(|a| a.get("run"))
            .and_then(|v| v.as_str())
            .unwrap_or("<missing>")
            .to_owned();
        let token = context
            .meta
            .get(KEY)
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        self.seen.lock().unwrap().push((run, token));
        self.in_flight.wait().await;
        Ok(CallToolResponse::Complete(CallToolResult::success(vec![
            ContentBlock::text("ok"),
        ])))
    }
}

/// A model with no state: it calls `record` with the run name from the first
/// user message, `CALLS_PER_RUN` times, and then stops.
struct CallingModel;

#[async_trait]
impl Model for CallingModel {
    async fn invoke(
        &self,
        req: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        let run = req
            .messages
            .iter()
            .find_map(|item| match item {
                Item::UserMessage { content } => content.iter().find_map(|part| match part {
                    ContentPart::Text { text } => Some(text.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .expect("user message with the run name");
        let done = req
            .messages
            .iter()
            .filter(|item| matches!(item, Item::ToolResult { .. }))
            .count();
        let events = if done < CALLS_PER_RUN {
            vec![
                ModelEvent::ToolCallDelta {
                    call_id: format!("{run}-{done}"),
                    name: Some("record".into()),
                    args_delta: serde_json::json!({ "run": run }).to_string(),
                },
                ModelEvent::Finish {
                    reason: FinishReason::ToolCalls,
                },
            ]
        } else {
            vec![
                ModelEvent::TokenDelta {
                    text: "done".into(),
                },
                ModelEvent::Finish {
                    reason: FinishReason::Stop,
                },
            ]
        };
        Ok(Box::pin(futures_util::stream::iter(
            events.into_iter().map(Ok),
        )))
    }

    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    fn provider(&self) -> &str {
        "stub"
    }

    fn model(&self) -> &str {
        "stub"
    }
}

/// Serve the stub over an in-process pipe and connect a handle to it. All runs
/// share this one connection. A pipe has no socket limit, so a loaded machine
/// cannot drop a call.
async fn connect_stub(seen: Seen) -> McpServerHandle {
    let server = StubServer {
        seen,
        in_flight: Arc::new(Barrier::new(RUNS)),
    };
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = server.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });
    McpServerHandle::connect_transport(client_io, McpConnectOptions::new())
        .await
        .expect("connect to stub")
}

fn token_of(run: &str) -> String {
    format!("token-of-{run}")
}

/// The calls that carried a value that is not the value of their own run.
fn mixed(seen: &[(String, Option<String>)]) -> Vec<&(String, Option<String>)> {
    seen.iter()
        .filter(|(run, token)| token.as_deref() != Some(token_of(run).as_str()))
        .collect()
}

/// Start `RUNS` agent runs at the same time and return what the server got.
/// `start` runs for each run before any run starts.
async fn drive<F>(meta: F, start: impl Fn(&str)) -> Vec<(String, Option<String>)>
where
    F: Fn(&ToolContext<RunData>) -> Option<JsonObject> + Send + Sync + 'static,
{
    let seen = Seen::default();
    let handle = connect_stub(seen.clone()).await;
    let tools: Vec<Arc<dyn Tool<RunData>>> = handle.tools_with_meta(meta);
    let agent: Arc<LlmAgent<RunData, CallingModel>> = Arc::new(LlmAgent {
        name: "caller".into(),
        description: "calls the stub".into(),
        instructions: Arc::new("") as Arc<dyn Instructions<RunData>>,
        model: Arc::new(CallingModel),
        tools,
        handoffs: Vec::new(),
        output_type: None,
        input_guardrails: Vec::new(),
        output_guardrails: Vec::new(),
        hooks: Vec::new(),
        model_settings: ModelSettings::new(),
        config: RunConfig::default(),
        _output: std::marker::PhantomData,
    });

    let names: Vec<String> = (0..RUNS).map(|i| format!("run-{i}")).collect();
    names.iter().for_each(|name| start(name));

    let runs: Vec<_> = names
        .into_iter()
        .map(|name| {
            let agent = agent.clone();
            tokio::spawn(async move {
                let ctx = RunContext::ephemeral(RunData {
                    delegation: token_of(&name),
                });
                let events: Vec<AgentEvent> = agent
                    .run(ctx, AgentInput::from_user_text(name))
                    .await
                    .expect("run starts")
                    .collect()
                    .await;
                assert!(
                    events
                        .iter()
                        .any(|e| matches!(e, AgentEvent::RunCompleted { .. })),
                    "run did not complete: {events:?}"
                );
            })
        })
        .collect();
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        for run in runs {
            run.await.expect("run task");
        }
    })
    .await
    .expect("runs did not finish");

    let seen = seen.lock().unwrap().clone();
    seen
}

fn meta_with(token: String) -> Option<JsonObject> {
    let mut meta = JsonObject::new();
    meta.insert(KEY.to_owned(), token.into());
    Some(meta)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_runs_each_send_their_own_value() {
    let seen = drive(|ctx| meta_with(ctx.user_ctx().delegation.clone()), |_| {}).await;
    assert_eq!(seen.len(), RUNS * CALLS_PER_RUN);
    assert_eq!(mixed(&seen), Vec::<&(String, Option<String>)>::new());
}

/// Control: the mistake that the function argument prevents. The function reads
/// a variable that all runs share. The same check must find the mix.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn control_a_shared_variable_mixes_the_values_and_the_check_finds_it() {
    let shared = Arc::new(Mutex::new(String::new()));
    let written = shared.clone();
    let seen = drive(
        move |_| meta_with(shared.lock().unwrap().clone()),
        move |run| *written.lock().unwrap() = token_of(run),
    )
    .await;
    assert_eq!(seen.len(), RUNS * CALLS_PER_RUN);
    // All runs wrote before any run read, so only the last writer is correct.
    assert_eq!(mixed(&seen).len(), (RUNS - 1) * CALLS_PER_RUN);
}
