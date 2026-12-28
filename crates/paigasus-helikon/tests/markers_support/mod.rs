//! The one check of all framework markers (SMA-1055). `markers.rs` runs it with the
//! markers on, and `markers_off.rs` runs it with the markers off. The switch is
//! process-wide, so each of them is a test binary of its own.

use std::sync::Arc;

use async_trait::async_trait;
use axum::{body::Body, http::Request, Router};
use futures_util::{
    stream::{self, BoxStream},
    StreamExt as _,
};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use paigasus_helikon::{
    anthropic::AnthropicModel,
    core::{
        markers, Agent, AgentError, AgentEvent, AgentInput, CancellationToken, ContentPart, Item,
        Model, ModelRequest, RunContext,
    },
    gemini::GeminiModel,
    litellm::LiteLlmModel,
    openai::OpenAiModel,
    runtime_actix, runtime_agentcore, runtime_axum,
};
use serde_json::Value;
use tower::ServiceExt as _;
use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};

/// An agent with a name and a description that no marker must hold.
struct SecretAgent;

#[async_trait]
impl Agent<()> for SecretAgent {
    fn name(&self) -> &str {
        "secret-agent-name"
    }
    fn description(&self) -> &str {
        "secret description"
    }
    async fn run(
        &self,
        _ctx: RunContext<()>,
        _input: AgentInput,
    ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
        Ok(stream::empty().boxed())
    }
}

/// The `User-Agent` of the one request that a call of `model` makes to `server`.
async fn user_agent_of(server: &MockServer, model: &dyn Model) -> Option<String> {
    server.reset().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(400))
        .mount(server)
        .await;
    let mut request = ModelRequest::new();
    request.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "hi".to_owned(),
        }],
    }];
    if let Ok(mut events) = model.invoke(request, CancellationToken::new()).await {
        while events.next().await.is_some() {}
    }
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 1, "{}", model.provider());
    requests[0]
        .headers
        .get("user-agent")
        .map(|value| value.to_str().expect("ASCII").to_owned())
}

/// The models of the four providers against `url`, with `client` or their own client.
fn models(url: &str, client: Option<reqwest::Client>) -> Vec<Box<dyn Model>> {
    let mut chat = OpenAiModel::chat("gpt-4o").api_key("k").base_url(url);
    let mut responses = OpenAiModel::responses("gpt-4o").api_key("k").base_url(url);
    let mut anthropic = AnthropicModel::messages("claude-sonnet-4-5")
        .api_key("k")
        .base_url(url);
    let mut gemini = GeminiModel::developer("gemini-2.5-flash")
        .api_key("k")
        .base_url(url);
    let mut litellm = LiteLlmModel::chat("m").api_key("k").base_url(url);
    if let Some(client) = client {
        chat = chat.http_client(client.clone());
        responses = responses.http_client(client.clone());
        anthropic = anthropic.http_client(client.clone());
        gemini = gemini.http_client(client.clone());
        litellm = litellm.http_client(client);
    }
    vec![
        Box::new(chat.build().unwrap()),
        Box::new(responses.build().unwrap()),
        Box::new(anthropic.build().unwrap()),
        Box::new(gemini.build().unwrap()),
        Box::new(litellm.build().unwrap()),
    ]
}

async fn get(router: Router, path: &str) -> (u16, Vec<u8>) {
    let response = router
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, body.to_vec())
}

fn json(body: &[u8]) -> Value {
    serde_json::from_slice(body).expect("JSON")
}

/// Write an answer to `HELIKON_MARKERS_DUMP`, so that a person can give the real bytes to
/// a detector. It does nothing without the variable.
fn dump(name: &str, body: &[u8]) {
    if let Ok(directory) = std::env::var("HELIKON_MARKERS_DUMP") {
        std::fs::write(std::path::Path::new(&directory).join(name), body).unwrap();
    }
}

async fn providers(on: bool) {
    let server = MockServer::start().await;
    let token = format!("paigasus-helikon/{}", markers::VERSION);
    for model in models(&server.uri(), None) {
        let user_agent = user_agent_of(&server, model.as_ref()).await;
        assert_eq!(
            user_agent,
            on.then(|| token.clone()),
            "{}",
            model.provider()
        );
        if let Some(user_agent) = user_agent {
            dump("user-agent.txt", user_agent.as_bytes());
        }
    }
    // A client of the app keeps its `User-Agent`.
    let client = reqwest::Client::builder()
        .user_agent("my-app/1.0")
        .build()
        .unwrap();
    for model in models(&server.uri(), Some(client)) {
        assert_eq!(
            user_agent_of(&server, model.as_ref()).await.as_deref(),
            Some("my-app/1.0"),
            "{}",
            model.provider()
        );
    }
}

fn check_openapi(body: &[u8], on: bool) {
    let info = &json(body)["info"];
    assert_eq!(
        info[markers::OPENAPI_VERSION_FIELD].as_str(),
        on.then_some(markers::VERSION)
    );
    assert_eq!(
        info["title"],
        if on {
            "Paigasus Helikon Agent Server"
        } else {
            "Agent Server"
        }
    );
    if !on {
        assert!(info.get("contact").is_none() && info.get("license").is_none());
        // The whole document: also the paths and the schemas.
        let document = json(body).to_string().to_lowercase();
        assert!(!document.contains("helikon"), "{document}");
    }
}

async fn runs_servers(on: bool) {
    let server = runtime_axum::AgentServer::<()>::builder()
        .agent(Arc::new(SecretAgent))
        .with_default_context()
        .build()
        .unwrap();
    let (status, body) = get(server.router(), "/openapi.json").await;
    assert_eq!(status, 200);
    check_openapi(&body, on);
    if on {
        dump("openapi.json", &body);
    }

    let server = runtime_actix::AgentServer::<()>::builder()
        .agent(Arc::new(SecretAgent))
        .with_default_context()
        .build()
        .unwrap();
    let app =
        actix_web::test::init_service(actix_web::App::new().configure(server.configure())).await;
    let request = actix_web::test::TestRequest::get()
        .uri("/openapi.json")
        .to_request();
    let body = actix_web::test::call_and_read_body(&app, request).await;
    check_openapi(&body, on);
}

fn agentcore(
    custom: Option<runtime_agentcore::AgentCard>,
    opt_in: bool,
) -> runtime_agentcore::AgentCoreServer<()> {
    let mut builder = runtime_agentcore::AgentCoreServer::<()>::builder()
        .agent(Arc::new(SecretAgent))
        .with_default_context();
    if let Some(card) = custom {
        builder = builder.agent_card(card);
    }
    if opt_in {
        builder = builder.agent_card_helikon_extension();
    }
    builder.build().unwrap()
}

async fn a2a_cards(on: bool) {
    let custom = runtime_agentcore::AgentCard {
        name: "custom".to_owned(),
        description: "hand-written".to_owned(),
        version: "9.9.9".to_owned(),
        url: None,
        protocol_version: "0.3.0".to_owned(),
        preferred_transport: "JSONRPC".to_owned(),
        capabilities: runtime_agentcore::AgentCapabilities { streaming: true },
        default_input_modes: vec!["text".to_owned()],
        default_output_modes: vec!["text".to_owned()],
        skills: vec![],
    };
    let entry = serde_json::json!([{"uri": markers::A2A_EXTENSION_URI}]);
    // The derived card, a custom card, and a custom card for which the developer asks.
    for (custom, opt_in, marked) in [
        (None, false, on),
        (Some(custom.clone()), false, false),
        (Some(custom), true, on),
    ] {
        let router = agentcore(custom, opt_in).a2a_router();
        let (status, body) = get(router, "/.well-known/agent-card.json").await;
        assert_eq!(status, 200);
        assert_eq!(
            json(&body)["capabilities"].get("extensions"),
            marked.then_some(&entry)
        );
        if marked {
            dump("agent-card.json", &body);
        }
    }
}

async fn agui_servers(on: bool) {
    let server = agentcore(None, false);
    let auth = Arc::new(Refuse);
    // The app asks for the route on a router that it merges or serves itself.
    let route = server
        .agui_route("/ag-ui")
        .auth(auth)
        .marker_route(true)
        .router();
    let (status, body) = get(route, markers::DOCUMENT_PATH).await;
    if on {
        assert_eq!(status, 200);
        // The two fields only: no agent name and no model.
        assert_eq!(
            json(&body),
            serde_json::json!({"framework": "helikon", "version": markers::VERSION})
        );
        dump("marker.json", &body);
    } else {
        assert_eq!(status, 404);
    }
}

/// Refuses each request, to show that the marker document needs no authentication.
struct Refuse;

#[async_trait]
impl runtime_axum::AuthLayer for Refuse {
    async fn authenticate(
        &self,
        _parts: &mut axum::http::request::Parts,
    ) -> Result<(), runtime_axum::AuthRejection> {
        Err(runtime_axum::AuthRejection {
            status: axum::http::StatusCode::UNAUTHORIZED,
            message: "no".to_owned(),
        })
    }
}

fn otel_scope(on: bool) {
    use opentelemetry::trace::{Span as _, Tracer as _};
    let exporter = InMemorySpanExporter::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(exporter.clone())
        .build();
    paigasus_helikon::otel::tracer(&provider)
        .start("span")
        .end();
    let spans = exporter.get_finished_spans().unwrap();
    let scope = &spans[0].instrumentation_scope;
    if on {
        assert_eq!(scope.name(), "paigasus-helikon");
        let facade = env!("CARGO_PKG_VERSION");
        assert_eq!(scope.version(), Some(facade));
    } else {
        assert_eq!(scope.name(), "");
        assert_eq!(scope.version(), None);
    }
}

pub async fn check_all_markers(on: bool) {
    providers(on).await;
    runs_servers(on).await;
    a2a_cards(on).await;
    agui_servers(on).await;
    otel_scope(on);
}
