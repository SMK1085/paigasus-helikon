//! Offline tests for the pinned behavior version. Rejected credentials are
//! replaced on retry. The same rejected key stops after three requests. An
//! expired token that follows a credential source outage is a transport error.
//! After Bedrock rejects an expired cached credential, the provider does not
//! send it again. A permanent identity failure is a refusal, so the retry
//! wrapper does not retry it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use aws_config::identity::IdentityCache;
use aws_config::retry::RetryConfig;
use aws_config::{Region, SdkConfig};
use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::{
    provider::future, provider::ProvideCredentials, Credentials, StaticStabilityEligible,
};
use aws_smithy_async::test_util::ManualTimeSource;
use aws_smithy_async::time::TimeSource;
use aws_smithy_runtime_api::client::http::{
    http_client_fn, HttpConnector, HttpConnectorFuture, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::http::{Response, StatusCode};
use aws_smithy_types::body::SdkBody;
use futures_core::stream::BoxStream;
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelCapabilities, ModelError, ModelEvent,
    ModelRequest, ToolChoice, ToolDef,
};
use paigasus_helikon_runtime_tokio::{RetryPolicy, RetryingModel};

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

/// One answer of a scripted credential source.
type Step = Result<Credentials, fn() -> CredentialsError>;

/// Returns a queue of results in order. The last item repeats. Counts calls.
#[derive(Debug, Clone)]
struct Scripted {
    queue: Arc<Mutex<VecDeque<Step>>>,
    calls: Arc<AtomicUsize>,
}

impl Scripted {
    /// `None` is a credential source outage.
    fn new(items: Vec<Option<Credentials>>) -> Self {
        Self::steps(
            items
                .into_iter()
                .map(|item| item.ok_or(source_timeout as fn() -> CredentialsError))
                .collect(),
        )
    }

    fn steps(steps: Vec<Step>) -> Self {
        Self {
            queue: Arc::new(Mutex::new(steps.into())),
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
        future::ProvideCredentials::ready(next.map_err(|error| error()))
    }
}

fn source_timeout() -> CredentialsError {
    CredentialsError::provider_timed_out(Duration::from_secs(5))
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
async fn invoke_once(model: &impl Model, req: ModelRequest) -> Vec<Result<ModelEvent, ModelError>> {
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

// ── A rejected credential is not sent again (SMA-948) ───────────────────────

/// A time source that follows the tokio clock. With a paused clock, the SDK and
/// `RetryingModel` then see the same time.
#[derive(Debug)]
struct TokioTimeSource {
    base: SystemTime,
    start: tokio::time::Instant,
}

impl TokioTimeSource {
    fn new(base: SystemTime) -> Self {
        Self {
            base,
            start: tokio::time::Instant::now(),
        }
    }
}

impl TimeSource for TokioTimeSource {
    fn now(&self) -> SystemTime {
        self.base + self.start.elapsed()
    }
}

/// The access key ID of each request, in the order of the requests.
fn sent_keys(http: &Switchable) -> Vec<String> {
    http.authorization_headers()
        .iter()
        .map(|header| {
            let (_, rest) = header
                .split_once("Credential=")
                .expect("the header has a credential");
            let (key, _) = rest.split_once('/').expect("the credential has a scope");
            key.to_owned()
        })
        .collect()
}

/// An expired marked key, then a source outage.
fn stale_then_outage() -> Scripted {
    Scripted::new(vec![Some(marked("AKIDSTALE", Some(at(1)))), outage()])
}

/// An expired marked key, then a source outage, then a new valid key.
fn stale_then_outage_then_new() -> Scripted {
    Scripted::new(vec![
        Some(marked("AKIDSTALE", Some(at(1)))),
        outage(),
        Some(marked("AKIDNEW", Some(at(FAR_FUTURE_SECS)))),
    ])
}

fn assert_not_sent(events: &[Result<ModelEvent, ModelError>]) {
    assert!(
        matches!(events, [Err(ModelError::Transport(t))] if t.contains("was not sent")),
        "expected one refusal, got {events:?}"
    );
}

fn assert_no_error(events: &[Result<ModelEvent, ModelError>]) {
    assert!(!events.iter().any(Result::is_err), "{events:?}");
}

#[tokio::test]
async fn later_calls_and_clones_send_no_request() {
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(stale_then_outage(), &http).load().await;
    let model = model_from(&sdk).await;

    assert_not_sent(&invoke_once(&model, hi()).await);
    assert_not_sent(&invoke_once(&model, hi()).await);
    let clone = model.clone();
    assert_not_sent(&invoke_once(&clone, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE"]);
}

#[tokio::test]
async fn a_new_key_on_the_sdk_retry_is_sent() {
    let creds = Scripted::new(vec![
        Some(marked("AKIDSTALE", Some(at(1)))),
        Some(marked("AKIDNEW", Some(at(FAR_FUTURE_SECS)))),
    ]);
    let http = Switchable::new(ok_200).first(expired_token());
    let sdk = sdk_loader(creds.clone(), &http).load().await;
    let model = model_from(&sdk).await;

    assert_no_error(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE", "AKIDNEW"]);
    assert_eq!(creds.calls(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_default_retry_policy_sends_one_request() {
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(stale_then_outage(), &http)
        .time_source(TokioTimeSource::new(at(T0_SECS)))
        .load()
        .await;
    let model = RetryingModel::new(model_from(&sdk).await, RetryPolicy::new());

    assert_not_sent(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE"]);
}

#[tokio::test]
async fn the_handle_recovers_with_a_new_key() {
    let clock = ManualTimeSource::new(at(T0_SECS));
    let creds = stale_then_outage_then_new();
    let http = Switchable::new(ok_200).first(expired_token());
    let sdk = sdk_loader(creds.clone(), &http)
        .time_source(clock.clone())
        .load()
        .await;
    let model = model_from(&sdk).await;

    assert_not_sent(&invoke_once(&model, hi()).await);
    // The refresh backoff of the SDK cache is 90 seconds or less.
    clock.advance(Duration::from_secs(91));
    assert_no_error(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE", "AKIDNEW"]);
    assert_eq!(creds.calls(), 3);
}

#[tokio::test(start_paused = true)]
async fn the_documented_policy_bridges_an_outage() {
    let creds = stale_then_outage_then_new();
    let http = Switchable::new(ok_200).first(expired_token());
    let sdk = sdk_loader(creds.clone(), &http)
        .time_source(TokioTimeSource::new(at(T0_SECS)))
        .load()
        .await;
    let policy = RetryPolicy::new()
        .max_attempts(6)
        .base_delay(Duration::from_secs(5))
        .max_delay(Duration::from_secs(60))
        .jitter(false);
    let model = RetryingModel::new(model_from(&sdk).await, policy);

    assert_no_error(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE", "AKIDNEW"]);
    assert_eq!(creds.calls(), 3);
}

#[tokio::test]
async fn the_same_key_with_a_new_expiry_stays_refused() {
    // The default cache does not take a rejected access key ID again, also with
    // a new expiry. It keeps the old identity.
    let creds = Scripted::new(vec![
        Some(marked("AKIDSTALE", Some(at(1)))),
        Some(marked("AKIDSTALE", Some(at(FAR_FUTURE_SECS)))),
    ]);
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(creds.clone(), &http).load().await;
    let model = model_from(&sdk).await;

    assert_not_sent(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE"]);
    assert_eq!(creds.calls(), 2);
}

#[tokio::test]
async fn a_lazy_cache_with_a_marked_source_stops_after_one_request() {
    let creds = Scripted::new(vec![Some(marked("AKIDSTALE", Some(at(1))))]);
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(creds.clone(), &http)
        .identity_cache(IdentityCache::lazy().build())
        .load()
        .await;
    let model = model_from(&sdk).await;

    assert_not_sent(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE"]);
    // The lazy cache asked the source again.
    assert_eq!(creds.calls(), 2);
}

#[tokio::test]
async fn without_sdk_retries_the_second_call_is_refused() {
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(stale_then_outage(), &http)
        .retry_config(RetryConfig::disabled())
        .load()
        .await;
    let model = model_from(&sdk).await;

    // The SDK makes no second attempt, so the first call gives the error of
    // the service.
    let first = invoke_once(&model, hi()).await;
    assert!(
        matches!(first.as_slice(), [Err(ModelError::Transport(t))] if t.contains("ExpiredTokenException")),
        "{first:?}"
    );
    assert_not_sent(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE"]);
}

// ── The last identity decides the result (SMA-955) ──────────────────────────

/// A chain that gives an expired marked key first and a static key after it.
fn stale_then_static(expiry: Option<SystemTime>) -> Scripted {
    Scripted::new(vec![
        Some(marked("AKIDSTALE", Some(at(1)))),
        Some(Credentials::new(
            "AKIDSTATIC",
            "secret",
            None,
            expiry,
            "static",
        )),
    ])
}

fn assert_static_key_is_other(events: &[Result<ModelEvent, ModelError>], http: &Switchable) {
    assert!(
        matches!(events, [Err(ModelError::Other(e))] if e.to_string().contains("ExpiredTokenException")),
        "{events:?}"
    );
    assert_eq!(sent_keys(http), ["AKIDSTALE", "AKIDSTATIC", "AKIDSTATIC"]);
}

#[tokio::test]
async fn a_static_key_after_a_stale_key_stays_other() {
    // Static session keys usually have no expiry, so the default cache accepts
    // them.
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(stale_then_static(None), &http).load().await;
    let model = model_from(&sdk).await;

    let events = invoke_once(&model, hi()).await;

    assert_static_key_is_other(&events, &http);
}

#[tokio::test]
async fn an_expired_static_key_after_a_stale_key_stays_other() {
    // The default cache refuses an unmarked key with a past expiry. The lazy
    // cache accepts it.
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(stale_then_static(Some(at(1))), &http)
        .identity_cache(IdentityCache::lazy().build())
        .load()
        .await;
    let model = model_from(&sdk).await;

    let events = invoke_once(&model, hi()).await;

    assert_static_key_is_other(&events, &http);
}

#[tokio::test]
async fn a_new_valid_key_after_a_stale_key_stays_other() {
    // The third attempt asks the source again. The cache does not take the
    // rejected key a second time, so it gives the same valid identity.
    let creds = Scripted::new(vec![
        Some(marked("AKIDSTALE", Some(at(1)))),
        Some(marked("AKIDNEW", Some(at(FAR_FUTURE_SECS)))),
    ]);
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(creds, &http).load().await;
    let model = model_from(&sdk).await;

    let events = invoke_once(&model, hi()).await;

    assert!(
        matches!(events.as_slice(), [Err(ModelError::Other(e))] if e.to_string().contains("ExpiredTokenException")),
        "{events:?}"
    );
    assert_eq!(sent_keys(&http), ["AKIDSTALE", "AKIDNEW", "AKIDNEW"]);
}

// ── Permanent identity failures (SMA-949) ───────────────────────────────────

fn denied() -> CredentialsError {
    CredentialsError::non_recoverable("denied")
}

fn sso_expired() -> CredentialsError {
    CredentialsError::source_expired("expired session")
}

fn bad_config() -> CredentialsError {
    CredentialsError::invalid_configuration("bad profile")
}

fn source_503() -> CredentialsError {
    CredentialsError::provider_error("503")
}

const PERMANENT_FAILURES: [fn() -> CredentialsError; 3] = [denied, sso_expired, bad_config];

/// Expects one `Refused` error and returns its reason.
fn refused_reason(events: &[Result<ModelEvent, ModelError>]) -> &str {
    match events {
        [Err(ModelError::Refused { reason })] => reason,
        other => panic!("expected one Refused error, got {other:?}"),
    }
}

/// Counts the `invoke` calls that reach the Bedrock model.
struct Counting {
    inner: BedrockModel,
    invokes: Arc<AtomicUsize>,
}

#[async_trait]
impl Model for Counting {
    async fn invoke(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        self.invokes.fetch_add(1, Ordering::SeqCst);
        self.inner.invoke(request, cancel).await
    }

    fn capabilities(&self) -> ModelCapabilities {
        self.inner.capabilities()
    }
}

/// A model with the default retry policy, and the count of its `invoke` calls.
/// The SDK clock follows the tokio clock.
async fn retrying_model(
    credentials: Scripted,
    http: &Switchable,
) -> (RetryingModel<Counting>, Arc<AtomicUsize>) {
    let sdk = sdk_loader(credentials, http)
        .time_source(TokioTimeSource::new(at(T0_SECS)))
        .load()
        .await;
    let invokes = Arc::<AtomicUsize>::default();
    let counting = Counting {
        inner: model_from(&sdk).await,
        invokes: invokes.clone(),
    };
    (RetryingModel::new(counting, RetryPolicy::new()), invokes)
}

/// The STS answer for a role that the caller cannot assume. The body is
/// hand-authored from the error format of the AWS query protocol.
fn sts_access_denied() -> Response {
    Response::new(
        StatusCode::try_from(403).unwrap(),
        SdkBody::from(concat!(
            r#"<ErrorResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">"#,
            "<Error><Type>Sender</Type><Code>AccessDenied</Code>",
            "<Message>User: arn:aws:iam::123456789012:user/test is not authorized ",
            "to perform: sts:AssumeRole</Message></Error>",
            "<RequestId>00000000-0000-0000-0000-000000000000</RequestId>",
            "</ErrorResponse>",
        )),
    )
}

#[tokio::test]
async fn a_denied_assume_role_is_refused() {
    let source = Credentials::new("AKIDSOURCE", "source-secret", None, None, "source");
    let sts_http = Switchable::new(sts_access_denied);
    let sts_sdk = sdk_loader(source.clone(), &sts_http).load().await;
    let role = aws_config::sts::AssumeRoleProvider::builder("arn:aws:iam::123456789012:role/test")
        .configure(&sts_sdk)
        .build_from_provider(source)
        .await;
    let http = Switchable::new(ok_200);
    let sdk = sdk_loader(role, &http).load().await;
    let model = model_from(&sdk).await;

    let events = invoke_once(&model, hi()).await;

    let reason = refused_reason(&events);
    assert!(reason.contains("AccessDenied"), "{reason}");
    assert!(
        reason.contains("is not authorized to perform: sts:AssumeRole"),
        "{reason}"
    );
    assert!(!reason.contains("source-secret"), "{reason}");
    assert!(!sts_http.authorization_headers().is_empty());
    assert!(http.authorization_headers().is_empty());
}

#[tokio::test]
async fn each_permanent_class_is_refused_without_a_request() {
    for failure in PERMANENT_FAILURES {
        let creds = Scripted::steps(vec![Err(failure)]);
        let http = Switchable::new(ok_200);
        let sdk = sdk_loader(creds.clone(), &http).load().await;
        let model = model_from(&sdk).await;

        let events = invoke_once(&model, hi()).await;

        refused_reason(&events);
        assert!(http.authorization_headers().is_empty(), "{:?}", failure());
        // The source gets one call. The cache does not keep
        // `InvalidConfiguration`, so this class shows that the SDK does not
        // retry an identity failure.
        assert_eq!(creds.calls(), 1, "{:?}", failure());
    }
}

#[tokio::test(start_paused = true)]
async fn the_retry_wrapper_does_not_retry_a_permanent_failure() {
    for failure in PERMANENT_FAILURES {
        let http = Switchable::new(ok_200);
        let (model, invokes) = retrying_model(Scripted::steps(vec![Err(failure)]), &http).await;

        let events = invoke_once(&model, hi()).await;

        refused_reason(&events);
        assert_eq!(invokes.load(Ordering::SeqCst), 1, "{:?}", failure());
    }
}

#[tokio::test(start_paused = true)]
async fn the_retry_wrapper_bridges_a_temporary_failure() {
    let creds = Scripted::steps(vec![
        Err(source_503),
        Ok(marked("AKIDOK", Some(at(FAR_FUTURE_SECS)))),
    ]);
    let http = Switchable::new(ok_200);
    let (model, invokes) = retrying_model(creds, &http).await;

    assert_no_error(&invoke_once(&model, hi()).await);

    assert_eq!(invokes.load(Ordering::SeqCst), 2);
    assert_eq!(sent_keys(&http), ["AKIDOK"]);
}

#[tokio::test]
async fn a_denied_refresh_with_valid_cached_keys_is_refused() {
    let clock = ManualTimeSource::new(at(T0_SECS));
    let creds = Scripted::steps(vec![
        Ok(marked("AKIDOK", Some(at(T0_SECS) + HOUR))),
        Err(denied),
        Ok(marked("AKIDNEW", Some(at(T0_SECS) + HOUR * 3))),
    ]);
    let http = Switchable::new(ok_200);
    let sdk = sdk_loader(creds.clone(), &http)
        .time_source(clock.clone())
        .load()
        .await;
    let model = model_from(&sdk).await;

    assert_no_error(&invoke_once(&model, hi()).await);

    // The cached key is still valid, but the cache raises the denial.
    clock.advance(Duration::from_secs(50 * 60));
    refused_reason(&invoke_once(&model, hi()).await);
    assert_eq!(sent_keys(&http), ["AKIDOK"]);
    assert_eq!(creds.calls(), 2);

    // The cache keeps the denial for 5 seconds or less.
    clock.advance(Duration::from_secs(6));
    assert_no_error(&invoke_once(&model, hi()).await);
    assert_eq!(sent_keys(&http), ["AKIDOK", "AKIDNEW"]);
    assert_eq!(creds.calls(), 3);
}

#[tokio::test]
async fn an_expired_session_with_valid_cached_keys_still_sends() {
    // This test records SDK behavior. The cache sends the valid key and does
    // not raise `SourceExpired`.
    let clock = ManualTimeSource::new(at(T0_SECS));
    let creds = Scripted::steps(vec![
        Ok(marked("AKIDOK", Some(at(T0_SECS) + HOUR))),
        Err(sso_expired),
    ]);
    let http = Switchable::new(ok_200);
    let sdk = sdk_loader(creds.clone(), &http)
        .time_source(clock.clone())
        .load()
        .await;
    let model = model_from(&sdk).await;

    assert_no_error(&invoke_once(&model, hi()).await);
    clock.advance(Duration::from_secs(50 * 60));
    assert_no_error(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDOK", "AKIDOK"]);
    assert_eq!(creds.calls(), 2);
}

#[tokio::test]
async fn a_denied_refresh_after_a_rejection_is_refused() {
    let clock = ManualTimeSource::new(at(T0_SECS));
    let creds = Scripted::steps(vec![Ok(marked("AKIDSTALE", Some(at(1)))), Err(denied)]);
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(creds.clone(), &http)
        .time_source(clock)
        .load()
        .await;
    let model = model_from(&sdk).await;

    refused_reason(&invoke_once(&model, hi()).await);
    refused_reason(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE"]);
    // The cache keeps the denial, so the second call does not ask the source.
    assert_eq!(creds.calls(), 2);
}

#[tokio::test]
async fn a_configuration_error_after_a_rejection_stays_transport() {
    let clock = ManualTimeSource::new(at(T0_SECS));
    let creds = Scripted::steps(vec![Ok(marked("AKIDSTALE", Some(at(1)))), Err(bad_config)]);
    let http = Switchable::new(expired_token);
    let sdk = sdk_loader(creds, &http).time_source(clock).load().await;
    let model = model_from(&sdk).await;

    // The cache treats this class as temporary and gives the old key again.
    assert_not_sent(&invoke_once(&model, hi()).await);

    assert_eq!(sent_keys(&http), ["AKIDSTALE"]);
}
