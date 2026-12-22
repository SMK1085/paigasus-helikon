//! Offline tests for the pinned behavior version. Rejected credentials are
//! replaced on retry. The same rejected key stops after three requests. An
//! expired token that follows a credential source outage is a transport error.
//! After Bedrock rejects an expired cached credential, the provider does not
//! send it again.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_config::identity::IdentityCache;
use aws_config::{Region, SdkConfig};
use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::{
    provider::future, provider::ProvideCredentials, Credentials, StaticStabilityEligible,
};
use aws_smithy_async::test_util::ManualTimeSource;
use aws_smithy_runtime_api::client::http::{
    http_client_fn, HttpConnector, HttpConnectorFuture, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::http::{Response, StatusCode};
use aws_smithy_types::body::SdkBody;
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelError, ModelEvent, ModelRequest, ToolChoice,
    ToolDef,
};

use crate::BedrockModel;

/// Returns a new access key, without an expiry, on each call.
#[derive(Debug, Default, Clone)]
struct RotatingKeys(Arc<AtomicUsize>);

impl ProvideCredentials for RotatingKeys {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        future::ProvideCredentials::ready(Ok(Credentials::new(
            format!("AKIDTEST{n}"),
            "secret",
            None,
            None,
            "rotating",
        )))
    }
}

/// Always returns the same access key, without an expiry.
#[derive(Debug, Default, Clone)]
struct FixedKey;

impl ProvideCredentials for FixedKey {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        future::ProvideCredentials::ready(Ok(Credentials::new(
            "AKIDTEST1",
            "secret",
            None,
            None,
            "fixed",
        )))
    }
}

/// Records each `Authorization` header. Rejects the first `reject` requests.
#[derive(Debug, Clone)]
struct RejectFirst {
    seen: Arc<Mutex<Vec<String>>>,
    reject: usize,
}

impl RejectFirst {
    fn new(reject: usize) -> Self {
        Self {
            seen: Arc::default(),
            reject,
        }
    }

    fn authorization_headers(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl HttpConnector for RejectFirst {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let mut seen = self.seen.lock().unwrap();
        seen.push(
            request
                .headers()
                .get("authorization")
                .unwrap_or("")
                .to_owned(),
        );
        let response = if seen.len() <= self.reject {
            expired_token()
        } else {
            Response::new(StatusCode::try_from(200).unwrap(), SdkBody::empty())
        };
        HttpConnectorFuture::ready(Ok(response))
    }
}

fn expired_token() -> Response {
    let mut r = Response::new(
        StatusCode::try_from(403).unwrap(),
        SdkBody::from(r#"{"message":"The security token included in the request is expired"}"#),
    );
    r.headers_mut()
        .insert("x-amzn-errortype", "ExpiredTokenException");
    r
}

/// Builds a model on the pinned behavior version, then reads one stream to the end.
async fn run(
    credentials: impl ProvideCredentials + 'static,
    http: &RejectFirst,
) -> Vec<Result<paigasus_helikon_core::ModelEvent, ModelError>> {
    let connector = SharedHttpConnector::new(http.clone());
    let sdk = aws_config::defaults(crate::builder::pinned_behavior_version())
        .empty_test_environment()
        .region(Region::new("us-east-1"))
        .credentials_provider(credentials)
        .http_client(http_client_fn(move |_, _| connector.clone()))
        .load()
        .await;
    let model = crate::BedrockModel::converse("anthropic.claude-sonnet-4-6")
        .sdk_config(&sdk)
        .build()
        .expect("the model builds");

    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    }];
    // The request goes out when the stream is read.
    model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke returns a stream")
        .collect()
        .await
}

#[tokio::test]
async fn rejected_credentials_are_replaced_on_retry() {
    let http = RejectFirst::new(1);
    let events = run(RotatingKeys::default(), &http).await;

    let auth = http.authorization_headers();
    assert_eq!(auth.len(), 2, "the SDK must retry one time, got {auth:?}");
    assert!(auth[0].contains("Credential=AKIDTEST1/"), "{auth:?}");
    assert!(auth[1].contains("Credential=AKIDTEST2/"), "{auth:?}");
    // The connector returns an empty 200 body, so only this error is relevant.
    assert!(
        !format!("{events:?}").contains("ExpiredTokenException"),
        "{events:?}"
    );
}

#[tokio::test]
async fn the_same_rejected_key_stops_after_three_requests() {
    let http = RejectFirst::new(usize::MAX);
    let events = run(FixedKey, &http).await;

    let auth = http.authorization_headers();
    assert_eq!(auth.len(), 3, "{auth:?}");
    assert!(
        auth.iter().all(|a| a.contains("Credential=AKIDTEST1/")),
        "{auth:?}"
    );
    assert!(
        matches!(events.as_slice(), [Err(ModelError::Other(e))] if e.to_string().contains("ExpiredTokenException")),
        "{events:?}"
    );
}

// ── Stale marked identity after a credential source outage (SMA-947) ─────────

type OnCall = Arc<dyn Fn(usize) + Send + Sync>;

/// Records the `Authorization` header and the body of each request. Pops the
/// next queued answer, or builds the fallback answer when the queue is empty.
#[derive(Clone)]
struct Switchable {
    seen: Arc<Mutex<Vec<String>>>,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    answers: Arc<Mutex<VecDeque<Response>>>,
    fallback: fn() -> Response,
    on_call: Option<OnCall>,
}

impl std::fmt::Debug for Switchable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Switchable").finish_non_exhaustive()
    }
}

impl Switchable {
    fn new(fallback: fn() -> Response) -> Self {
        Self {
            seen: Arc::default(),
            bodies: Arc::default(),
            answers: Arc::default(),
            fallback,
            on_call: None,
        }
    }

    fn first(self, answer: Response) -> Self {
        self.answers.lock().unwrap().push_back(answer);
        self
    }

    fn on_call(mut self, f: impl Fn(usize) + Send + Sync + 'static) -> Self {
        self.on_call = Some(Arc::new(f));
        self
    }

    fn authorization_headers(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl HttpConnector for Switchable {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let n = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(
                request
                    .headers()
                    .get("authorization")
                    .unwrap_or("")
                    .to_owned(),
            );
            seen.len()
        };
        self.bodies
            .lock()
            .unwrap()
            .push(request.body().bytes().unwrap_or_default().to_vec());
        let answer = self.answers.lock().unwrap().pop_front();
        let response = answer.unwrap_or_else(self.fallback);
        if let Some(hook) = &self.on_call {
            hook(n);
        }
        HttpConnectorFuture::ready(Ok(response))
    }
}

fn ok_200() -> Response {
    Response::new(StatusCode::try_from(200).unwrap(), SdkBody::empty())
}

fn validation_rejects_forced_choice() -> Response {
    let mut r = Response::new(
        StatusCode::try_from(400).unwrap(),
        SdkBody::from(
            r#"{"message":"This model doesn't support the toolConfig.toolChoice.any field."}"#,
        ),
    );
    r.headers_mut()
        .insert("x-amzn-errortype", "ValidationException");
    r
}

/// Returns a queue of results in order. The last item repeats. Counts calls.
/// `None` is a credential source outage.
#[derive(Debug, Clone)]
struct Scripted {
    queue: Arc<Mutex<VecDeque<Option<Credentials>>>>,
    calls: Arc<AtomicUsize>,
}

impl Scripted {
    fn new(items: Vec<Option<Credentials>>) -> Self {
        Self {
            queue: Arc::new(Mutex::new(items.into())),
            calls: Arc::default(),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ProvideCredentials for Scripted {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut q = self.queue.lock().unwrap();
        let next = if q.len() > 1 {
            q.pop_front().unwrap()
        } else {
            q.front().cloned().expect("the script has an item")
        };
        future::ProvideCredentials::ready(
            next.ok_or_else(|| CredentialsError::provider_timed_out(Duration::from_secs(5))),
        )
    }
}

/// Credentials that carry the `StaticStabilityEligible` marker.
fn marked(key: &str, expiry: Option<SystemTime>) -> Credentials {
    let mut c = Credentials::new(key, "secret", None, expiry, "scripted");
    c.set_property(StaticStabilityEligible::default());
    c
}

fn outage() -> Option<Credentials> {
    None
}

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

const T0_SECS: u64 = 1_000_000;
/// A time far after the real clock, for tests that use the system time source.
const FAR_FUTURE_SECS: u64 = 4_000_000_000;
const HOUR: Duration = Duration::from_secs(3600);

const FORCED_TOOL_MODEL: &str = "global.anthropic.claude-sonnet-5";

fn sdk_loader(
    credentials: impl ProvideCredentials + 'static,
    http: &Switchable,
) -> aws_config::ConfigLoader {
    let connector = SharedHttpConnector::new(http.clone());
    aws_config::defaults(crate::builder::pinned_behavior_version())
        .empty_test_environment()
        .region(Region::new("us-east-1"))
        .credentials_provider(credentials)
        .http_client(http_client_fn(move |_, _| connector.clone()))
}

async fn model_from(sdk: &SdkConfig) -> BedrockModel {
    model_with(sdk, "anthropic.claude-sonnet-4-6").await
}

async fn model_with(sdk: &SdkConfig, id: &str) -> BedrockModel {
    BedrockModel::converse(id)
        .sdk_config(sdk)
        .build()
        .expect("the model builds")
}

fn hi() -> ModelRequest {
    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text { text: "hi".into() }],
    }];
    req
}

/// Starts one invoke and reads its stream to the end.
async fn invoke_once(
    model: &BedrockModel,
    req: ModelRequest,
) -> Vec<Result<ModelEvent, ModelError>> {
    model
        .invoke(req, CancellationToken::new())
        .await
        .expect("invoke returns a stream")
        .collect()
        .await
}

#[tokio::test]
async fn outage_with_marked_expired_credentials_gives_transport() {
    let creds = Scripted::new(vec![Some(marked("AKIDSTALE", Some(at(1)))), outage()]);
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(creds.clone(), &http).load().await;
    let model = model_from(&sdk).await;
    let events = invoke_once(&model, hi()).await;

    match events.as_slice() {
        [Err(ModelError::Transport(t))] => {
            assert!(t.contains("was not sent"), "{t}");
            assert!(!t.contains("AKIDSTALE"), "{t}");
        }
        other => panic!("expected one Transport error, got {other:?}"),
    }
    let auth = http.authorization_headers();
    assert_eq!(auth.len(), 1, "{auth:?}");
    assert!(
        auth.iter().all(|a| a.contains("Credential=AKIDSTALE/")),
        "{auth:?}"
    );
    assert_eq!(creds.calls(), 2, "one success and one failure");
}

#[tokio::test]
async fn outage_after_the_clock_passes_the_expiry_gives_transport() {
    let clock = ManualTimeSource::new(at(T0_SECS));
    let creds = Scripted::new(vec![
        Some(marked("AKIDOK", Some(at(T0_SECS) + HOUR))),
        outage(),
    ]);
    let http = Switchable::new(ok_200);
    let sdk = sdk_loader(creds.clone(), &http)
        .time_source(clock.clone())
        .load()
        .await;
    let model = model_from(&sdk).await;

    let first = invoke_once(&model, hi()).await;
    assert!(
        !first.iter().any(Result::is_err),
        "the first invoke succeeds: {first:?}"
    );

    clock.advance(HOUR * 2);
    // Bedrock now rejects each request. The queue is shared with the client.
    for _ in 0..3 {
        http.answers.lock().unwrap().push_back(expired_token());
    }
    let second = invoke_once(&model, hi()).await;
    assert!(
        matches!(second.as_slice(), [Err(ModelError::Transport(_))]),
        "{second:?}"
    );
    assert_eq!(http.authorization_headers().len(), 2, "1 + 1 requests");
}

#[tokio::test]
async fn expired_unmarked_credentials_fail_before_the_send() {
    let creds = Scripted::new(vec![Some(Credentials::new(
        "AKIDOLD",
        "s",
        None,
        Some(at(1)),
        "t",
    ))]);
    let http = Switchable::new(ok_200);
    let sdk = sdk_loader(creds, &http).load().await;
    let model = model_from(&sdk).await;
    let events = invoke_once(&model, hi()).await;

    assert!(
        matches!(events.as_slice(), [Err(ModelError::Transport(_))]),
        "{events:?}"
    );
    assert!(http.authorization_headers().is_empty());
}

#[tokio::test]
async fn lazy_cache_with_unmarked_stale_keys_stays_other() {
    let creds = Scripted::new(vec![Some(Credentials::new(
        "AKIDOLD",
        "s",
        None,
        Some(at(1)),
        "t",
    ))]);
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(creds, &http)
        .identity_cache(IdentityCache::lazy().build())
        .load()
        .await;
    let model = model_from(&sdk).await;
    let events = invoke_once(&model, hi()).await;

    assert!(
        matches!(events.as_slice(), [Err(ModelError::Other(e))] if e.to_string().contains("ExpiredTokenException")),
        "{events:?}"
    );
    assert!(!http.authorization_headers().is_empty());
}

#[tokio::test]
async fn a_client_without_an_identity_cache_stays_other() {
    let creds = Scripted::new(vec![Some(marked("AKIDSTALE", Some(at(1)))), outage()]);
    let http = Switchable::new(expired_token);
    let connector = SharedHttpConnector::new(http.clone());
    let conf = aws_sdk_bedrockruntime::Config::builder()
        .behavior_version(crate::builder::pinned_behavior_version())
        .region(Region::new("us-east-1"))
        .credentials_provider(creds)
        .http_client(http_client_fn(move |_, _| connector.clone()))
        .build();
    let client = aws_sdk_bedrockruntime::Client::from_conf(conf);
    let model = BedrockModel::converse("anthropic.claude-sonnet-4-6")
        .client(client)
        .build()
        .expect("the model builds");
    let events = invoke_once(&model, hi()).await;

    assert!(
        matches!(events.as_slice(), [Err(ModelError::Other(_))]),
        "{events:?}"
    );
}

#[tokio::test]
async fn the_cache_stays_shared_through_the_probe() {
    let creds = Scripted::new(vec![Some(marked("AKIDOK", Some(at(4_000_000_000))))]);
    let http = Switchable::new(ok_200);
    let sdk = sdk_loader(creds.clone(), &http).load().await;
    let model = model_from(&sdk).await;

    invoke_once(&model, hi()).await;
    invoke_once(&model, hi()).await;

    assert_eq!(creds.calls(), 1, "the second send reuses the cached key");
    assert_eq!(http.authorization_headers().len(), 2);
}

#[tokio::test]
async fn the_fallback_send_is_probed() {
    let clock = ManualTimeSource::new(at(T0_SECS));
    let hook_clock = clock.clone();
    let creds = Scripted::new(vec![
        Some(marked("AKIDOK", Some(at(T0_SECS) + HOUR))),
        outage(),
    ]);
    let http = Switchable::new(expired_token)
        .first(validation_rejects_forced_choice())
        .on_call(move |n| {
            if n == 1 {
                hook_clock.advance(HOUR * 2);
            }
        });
    let sdk = sdk_loader(creds, &http)
        .time_source(clock.clone())
        .load()
        .await;
    let model = model_with(&sdk, FORCED_TOOL_MODEL).await;

    let mut req = hi();
    req.tools = vec![ToolDef::new(
        "lookup",
        "a tool",
        serde_json::json!({"type": "object"}),
    )];
    req.model_settings.tool_choice = Some(ToolChoice::Required);
    let events = invoke_once(&model, req).await;

    assert!(
        matches!(events.as_slice(), [Err(ModelError::Transport(_))]),
        "{events:?}"
    );
    let auth = http.authorization_headers();
    assert_eq!(auth.len(), 2, "1 + 1 requests: {auth:?}");
    assert!(auth[0].contains("Credential=AKIDOK/"), "{auth:?}");
    let bodies = http.bodies.lock().unwrap();
    assert_ne!(
        bodies[0], bodies[1],
        "the second send is the native request"
    );
}

#[tokio::test]
async fn the_fallback_send_has_its_own_flag() {
    // The first send gets an expired marked identity, so its flag is set. Bedrock
    // answers it with the forced-choice rejection. The fallback send finds the
    // expired identity in the cache, so the cache asks the source again. The
    // source now gives a valid identity. The flag of the fallback send stays
    // clear, so its `ExpiredTokenException` is `Other`.
    let creds = Scripted::new(vec![
        Some(marked("AKIDOLD", Some(at(1)))),
        Some(marked("AKIDNEW", Some(at(FAR_FUTURE_SECS)))),
    ]);
    let http = Switchable::new(expired_token).first(validation_rejects_forced_choice());
    let sdk = sdk_loader(creds.clone(), &http).load().await;
    let model = model_with(&sdk, FORCED_TOOL_MODEL).await;

    let mut req = hi();
    req.tools = vec![ToolDef::new(
        "lookup",
        "a tool",
        serde_json::json!({"type": "object"}),
    )];
    req.model_settings.tool_choice = Some(ToolChoice::Required);
    let events = invoke_once(&model, req).await;

    assert!(
        matches!(events.as_slice(), [Err(ModelError::Other(e))] if e.to_string().contains("ExpiredTokenException")),
        "{events:?}"
    );
    let auth = http.authorization_headers();
    assert_eq!(auth.len(), 4, "1 + 3 requests: {auth:?}");
    assert!(auth[0].contains("Credential=AKIDOLD/"), "{auth:?}");
    assert!(auth[1].contains("Credential=AKIDNEW/"), "{auth:?}");
}
