//! The replay of reasoning items over HTTP (SMA-980): a full tool loop with
//! `store(false)`, and the one more request after a refused reasoning item.
//!
//! All bodies are HAND-AUTHORED, not captured. The 400 body has the code that
//! the live spike of the design saw. The 404 body has the shape of the answer
//! for a stored item that the vendor does not know.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use paigasus_helikon_core::{
    AgentInput, CancellationToken, ContentPart, Item, LlmAgent, Model, ModelError, ModelEvent,
    ModelRequest, RunConfig, RunContext, Runner, Tool, ToolContext, ToolError, ToolOutput,
};
use paigasus_helikon_providers_openai::{OpenAiModel, ReasoningEffort, PROVIDER_DATA_KEY};
use paigasus_helikon_runtime_tokio::TokioRunner;
use serde_json::{json, Value};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// One assistant turn with a layout of a reasoning item and a call, and the
/// result of the call.
fn history(encrypted: bool) -> ModelRequest {
    let mut reasoning = json!({"id":"rs_1","summary":[],"encrypted_content":"enc"});
    if !encrypted {
        reasoning
            .as_object_mut()
            .unwrap()
            .remove("encrypted_content");
    }
    let layout = json!({
        "v": 1,
        "origin": {"provider": "openai", "model": "gpt-5"},
        "items": [
            {"type":"reasoning","item":reasoning},
            {"type":"call","id":"fc_1","call_id":"c1","arguments":"{}"}
        ]
    });
    let mut req = ModelRequest::new();
    req.messages = vec![
        Item::UserMessage {
            content: vec![ContentPart::Text {
                text: "hi".to_owned(),
            }],
        },
        Item::AssistantMessage {
            content: vec![ContentPart::ProviderData {
                provider: PROVIDER_DATA_KEY.to_owned(),
                call_id: None,
                data: layout,
            }],
            agent: None,
        },
        Item::ToolCall {
            call_id: "c1".to_owned(),
            name: "get_balance".to_owned(),
            args: json!({}),
        },
        Item::ToolResult {
            call_id: "c1".to_owned(),
            content: vec![ContentPart::Text {
                text: "7".to_owned(),
            }],
        },
    ];
    req
}

fn error(status: u16, body: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

fn refused() -> ResponseTemplate {
    error(
        400,
        r#"{"error":{"message":"m","type":"invalid_request_error","code":"invalid_encrypted_content"}}"#,
    )
}

fn not_found() -> ResponseTemplate {
    error(
        404,
        r#"{"error":{"message":"Item with id 'rs_1' not found.","type":"invalid_request_error","code":null}}"#,
    )
}

fn text_stream() -> ResponseTemplate {
    let body = concat!(
        "data: {\"type\":\"response.output_text.delta\",\"sequence_number\":1,",
        "\"item_id\":\"msg_01\",\"output_index\":0,\"content_index\":0,\"delta\":\"ok\"}\n\n",
        "data: {\"type\":\"response.completed\",\"sequence_number\":2,\"response\":",
        "{\"id\":\"resp_01\",\"object\":\"response\",\"created_at\":1,\"model\":\"gpt-5\",",
        "\"output\":[],\"status\":\"completed\"}}\n\n",
    );
    ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/event-stream")
}

/// A server that gives the `answers` in order, one for each request. After
/// them it gives a text stream, so that a request too many is visible and no
/// test hangs.
async fn serve(answers: Vec<ResponseTemplate>) -> MockServer {
    let server = MockServer::start().await;
    for answer in answers {
        Mock::given(method("POST"))
            .and(path("/responses"))
            .respond_with(answer)
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(text_stream())
        .mount(&server)
        .await;
    server
}

fn model(server: &MockServer) -> OpenAiModel {
    OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .build()
        .unwrap()
}

async fn run(
    server: &MockServer,
    request: ModelRequest,
    cancel: CancellationToken,
) -> Vec<Result<ModelEvent, ModelError>> {
    model(server)
        .invoke(request, cancel)
        .await
        .expect("the request starts")
        .collect()
        .await
}

/// The bodies of the requests that the server received.
async fn bodies(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| r.body_json().unwrap())
        .collect()
}

/// The reasoning item `id` as the vendor gives it with `store: false`.
fn reasoning_item(id: &str) -> Value {
    json!({"type":"reasoning","id":id,"summary":[],"encrypted_content":format!("enc_{id}")})
}

fn call_item(id: &str, call_id: &str, arguments: &str) -> Value {
    json!({
        "type": "function_call",
        "id": id,
        "call_id": call_id,
        "name": "lookup",
        "arguments": arguments,
        "status": "completed",
    })
}

/// A stream with one `response.output_item.done` event for each item.
fn items_stream(items: &[Value]) -> ResponseTemplate {
    let mut events: Vec<Value> = items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            json!({
                "type": "response.output_item.done",
                "sequence_number": index,
                "output_index": index,
                "item": item,
            })
        })
        .collect();
    events.push(json!({
        "type": "response.completed",
        "sequence_number": items.len(),
        "response": {
            "id": "resp_01",
            "object": "response",
            "created_at": 1,
            "model": "gpt-5",
            "output": items,
            "status": "completed",
        },
    }));
    let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    ResponseTemplate::new(200).set_body_raw(body.into_bytes(), "text/event-stream")
}

/// A tool that accepts all arguments.
struct LookupTool {
    schema: Value,
}

#[async_trait::async_trait]
impl Tool<()> for LookupTool {
    fn name(&self) -> &str {
        "lookup"
    }
    fn description(&self) -> &str {
        "Look up a value"
    }
    fn schema(&self) -> &Value {
        &self.schema
    }
    async fn invoke(&self, _ctx: &ToolContext<()>, _args: Value) -> Result<ToolOutput, ToolError> {
        Ok(ToolOutput::new(json!("found")))
    }
}

/// The type of each `input` item, and the id that identifies it.
fn outline(body: &Value) -> Vec<(String, String)> {
    body["input"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let kind = item["type"].as_str().unwrap().to_owned();
            let id = match kind.as_str() {
                "reasoning" => &item["id"],
                "message" => &item["role"],
                _ => &item["call_id"],
            };
            (kind, id.as_str().unwrap().to_owned())
        })
        .collect()
}

#[tokio::test]
async fn a_tool_loop_sends_the_reasoning_back() {
    // Another key order and other spaces than a serialization gives.
    const ARGS_B: &str = r#"{"z": 1, "a": "b"}"#;
    const ARGS_A: &str = r#"{"z": 2, "a": "a"}"#;
    const ARGS_C: &str = r#"{ "a":"c" }"#;
    let server = serve(vec![
        items_stream(&[
            reasoning_item("rs_1"),
            call_item("fc_1", "call_b", ARGS_B),
            reasoning_item("rs_2"),
            call_item("fc_2", "call_a", ARGS_A),
        ]),
        items_stream(&[reasoning_item("rs_3"), call_item("fc_3", "call_c", ARGS_C)]),
    ])
    .await;
    let agent = LlmAgent::builder::<()>()
        .name("looker")
        .model(
            OpenAiModel::responses("gpt-5")
                .api_key("sk-test")
                .base_url(server.uri())
                .store(false)
                .build()
                .unwrap(),
        )
        .instructions("You look up values.")
        .tool(LookupTool {
            schema: json!({"type": "object", "properties": {}}),
        })
        .build();

    let result = TokioRunner
        .run(
            &agent,
            RunContext::ephemeral(()),
            AgentInput::from_user_text("hi"),
            RunConfig::default(),
        )
        .await
        .expect("the run ends");
    assert_eq!(result.final_output, "ok");

    let bodies = bodies(&server).await;
    assert_eq!(bodies.len(), 3, "{bodies:#?}");
    for body in &bodies {
        assert_eq!(body["store"], json!(false), "{body:#}");
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    }

    let pairs = |list: &[(&str, &str)]| -> Vec<(String, String)> {
        list.iter()
            .map(|(kind, id)| ((*kind).to_owned(), (*id).to_owned()))
            .collect()
    };
    // The runner decides the order of the two results, so sort them.
    let mut second_outline = outline(&bodies[1]);
    second_outline[6..].sort();
    assert_eq!(
        second_outline,
        pairs(&[
            ("message", "system"),
            ("message", "user"),
            ("reasoning", "rs_1"),
            ("function_call", "call_b"),
            ("reasoning", "rs_2"),
            ("function_call", "call_a"),
            ("function_call_output", "call_a"),
            ("function_call_output", "call_b"),
        ]),
        "{:#}",
        bodies[1]
    );
    let second = bodies[1]["input"].as_array().unwrap();
    assert_eq!(second[2], reasoning_item("rs_1"));
    assert_eq!(second[3]["arguments"], ARGS_B);
    assert_eq!(second[4], reasoning_item("rs_2"));
    assert_eq!(second[5]["arguments"], ARGS_A);

    let third = bodies[2]["input"].as_array().unwrap();
    assert_eq!(third[..second.len()], second[..], "{:#}", bodies[2]);
    assert_eq!(
        outline(&bodies[2])[second.len()..],
        pairs(&[
            ("reasoning", "rs_3"),
            ("function_call", "call_c"),
            ("function_call_output", "call_c"),
        ]),
        "{:#}",
        bodies[2]
    );
    assert_eq!(third[second.len() + 1]["arguments"], ARGS_C);
}

fn completed(items: &[Result<ModelEvent, ModelError>]) -> bool {
    items.iter().all(Result::is_ok) && matches!(items.last(), Some(Ok(ModelEvent::Finish { .. })))
}

/// The second body is the first body with no `reasoning` item.
fn assert_second_lacks_reasoning(bodies: &[Value]) {
    assert_eq!(bodies.len(), 2, "{bodies:#?}");
    let mut expected = bodies[0].clone();
    let input = expected["input"].as_array_mut().unwrap();
    let before = input.len();
    input.retain(|item| item["type"] != "reasoning");
    assert_eq!(input.len(), before - 1, "control: the first body has one");
    assert_eq!(bodies[1], expected);
}

#[tokio::test]
async fn a_refused_reasoning_item_gives_one_more_request() {
    let server = serve(vec![refused()]).await;
    let items = run(&server, history(true), CancellationToken::new()).await;
    assert!(completed(&items), "{items:?}");
    assert_second_lacks_reasoning(&bodies(&server).await);
}

#[tokio::test]
async fn the_second_request_has_the_same_effort() {
    let server = serve(vec![refused()]).await;
    let items: Vec<_> = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(server.uri())
        .reasoning_effort(ReasoningEffort::High)
        .build()
        .unwrap()
        .invoke(history(true), CancellationToken::new())
        .await
        .expect("the request starts")
        .collect()
        .await;
    assert!(completed(&items), "{items:?}");
    let bodies = bodies(&server).await;
    assert_second_lacks_reasoning(&bodies);
    assert_eq!(bodies[1]["reasoning"], json!({"effort": "high"}));
}

#[tokio::test]
async fn the_second_error_counts() {
    let server = serve(vec![refused(), ResponseTemplate::new(503)]).await;
    let items = run(&server, history(true), CancellationToken::new()).await;
    assert!(
        matches!(items.as_slice(), [Err(ModelError::Unavailable)]),
        "{items:?}"
    );
    assert_second_lacks_reasoning(&bodies(&server).await);
}

#[tokio::test]
async fn a_second_refusal_ends_it() {
    let server = serve(vec![refused(), refused()]).await;
    let items = run(&server, history(true), CancellationToken::new()).await;
    assert!(
        matches!(
            items.as_slice(),
            [Err(ModelError::Rejected { status: 400, .. })]
        ),
        "{items:?}"
    );
    assert_second_lacks_reasoning(&bodies(&server).await);
}

#[tokio::test]
async fn no_reasoning_no_second_request() {
    let server = serve(vec![refused()]).await;
    let mut request = history(true);
    request.messages.truncate(1);
    let items = run(&server, request, CancellationToken::new()).await;
    assert!(
        matches!(
            items.as_slice(),
            [Err(ModelError::Rejected { status: 400, .. })]
        ),
        "{items:?}"
    );
    assert_eq!(bodies(&server).await.len(), 1);
}

#[tokio::test]
async fn a_deleted_stored_item_gives_one_more_request() {
    let server = serve(vec![not_found()]).await;
    let items = run(&server, history(false), CancellationToken::new()).await;
    assert!(completed(&items), "{items:?}");
    let bodies = bodies(&server).await;
    assert_eq!(bodies[0].get("store"), None, "{bodies:#?}");
    assert_second_lacks_reasoning(&bodies);
}

#[tokio::test]
async fn a_404_with_encrypted_reasoning_gives_no_second_request() {
    let server = serve(vec![not_found()]).await;
    let items = run(&server, history(true), CancellationToken::new()).await;
    assert!(
        matches!(
            items.as_slice(),
            [Err(ModelError::Rejected { status: 404, message, .. })]
                if message == "Item with id 'rs_1' not found."
        ),
        "{items:?}"
    );
    assert_eq!(bodies(&server).await.len(), 1);
}

#[tokio::test]
async fn another_400_gives_no_second_request() {
    let server = serve(vec![error(
        400,
        r#"{"error":{"message":"m","type":"invalid_request_error","code":"invalid_prompt"}}"#,
    )])
    .await;
    let items = run(&server, history(true), CancellationToken::new()).await;
    assert!(
        matches!(
            items.as_slice(),
            [Err(ModelError::Rejected { status: 400, .. })]
        ),
        "{items:?}"
    );
    assert_eq!(bodies(&server).await.len(), 1);
}

/// A server that is not OpenAI can return reasoning with no encrypted content
/// and refuse it in the next request.
#[tokio::test]
async fn a_422_with_bare_reasoning_gives_one_more_request() {
    let server = serve(vec![error(
        422,
        r#"{"error":{"message":"m","type":"invalid_request_error"}}"#,
    )])
    .await;
    let items = run(&server, history(false), CancellationToken::new()).await;
    assert!(completed(&items), "{items:?}");
    assert_second_lacks_reasoning(&bodies(&server).await);
}

#[tokio::test]
async fn a_429_or_a_503_gives_no_second_request() {
    for status in [429, 503] {
        // The code of the refusal does not count with another status.
        let server = serve(vec![error(
            status,
            r#"{"error":{"message":"m","code":"invalid_encrypted_content"}}"#,
        )])
        .await;
        let items = run(&server, history(false), CancellationToken::new()).await;
        assert!(matches!(items.as_slice(), [Err(_)]), "{status}: {items:?}");
        assert_eq!(bodies(&server).await.len(), 1, "{status}");
    }
}

#[tokio::test]
async fn a_cancel_stops_the_second_request() {
    const ANSWER_DELAY: Duration = Duration::from_secs(2);
    let server = serve(vec![refused().set_delay(ANSWER_DELAY)]).await;
    let cancel = CancellationToken::new();
    let started = Instant::now();
    // Cancels when the server has the first request. Its answer is pending.
    let canceller = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while bodies(&server).await.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the server gets the first request");
        cancel.cancel();
    };
    let (items, ()) = tokio::join!(run(&server, history(true), cancel.clone()), canceller);
    assert!(items.is_empty(), "{items:?}");
    let elapsed = started.elapsed();
    assert!(
        elapsed < ANSWER_DELAY,
        "the stream waited for the answer: {elapsed:?}"
    );
    // Longer than the delay of the answer.
    tokio::time::sleep(ANSWER_DELAY + Duration::from_millis(100)).await;
    assert_eq!(bodies(&server).await.len(), 1);
}

thread_local! {
    /// The token that the WARN line of the retry cancels, on this thread.
    static CANCEL_ON_WARN: RefCell<Option<CancellationToken>> = const { RefCell::new(None) };
}

/// Cancels [`CANCEL_ON_WARN`] at a WARN line of the Responses backend. That
/// line comes after the first answer and before the second request.
struct CancelOnWarn;

impl<S: tracing::Subscriber> Layer<S> for CancelOnWarn {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        if *meta.level() == tracing::Level::WARN && meta.target() == "paigasus::openai::responses" {
            CANCEL_ON_WARN.with(|token| {
                if let Some(token) = token.borrow().as_ref() {
                    token.cancel();
                }
            });
        }
    }
}

/// The cancel comes after the first answer and before the second request. The
/// default current-thread runtime polls the stream on this thread.
#[tokio::test]
async fn a_cancel_between_the_two_requests_stops_the_second_one() {
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(CancelOnWarn))
        .expect("no other test of this binary sets a subscriber");
    tracing::callsite::rebuild_interest_cache();
    let cancel = CancellationToken::new();
    CANCEL_ON_WARN.with(|token| *token.borrow_mut() = Some(cancel.clone()));

    let server = serve(vec![refused()]).await;
    let items = run(&server, history(true), cancel.clone()).await;

    assert!(cancel.is_cancelled(), "control: the WARN line came");
    assert!(items.is_empty(), "{items:?}");
    assert_eq!(bodies(&server).await.len(), 1);
}
