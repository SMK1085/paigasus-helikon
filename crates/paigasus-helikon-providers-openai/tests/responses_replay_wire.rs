//! A refused reasoning item gives one more request with no reasoning items
//! (SMA-980).
//!
//! All bodies are HAND-AUTHORED, not captured. The 400 body has the code that
//! the live spike of the design saw. The 404 body has the shape of the answer
//! for a deleted stored item.

use std::cell::RefCell;
use std::time::Duration;

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_openai::{OpenAiModel, PROVIDER_DATA_KEY};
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
    let server = serve(vec![refused().set_delay(Duration::from_millis(200))]).await;
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        canceller.cancel();
    });
    let items = run(&server, history(true), cancel).await;
    assert!(items.is_empty(), "{items:?}");
    // Longer than the delay of the answer.
    tokio::time::sleep(Duration::from_millis(300)).await;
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
