//! Offline tests for the pinned behavior version. Rejected credentials are
//! replaced on retry. The same rejected key stops after three requests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use aws_config::Region;
use aws_credential_types::{provider::future, provider::ProvideCredentials, Credentials};
use aws_smithy_runtime_api::client::http::{
    http_client_fn, HttpConnector, HttpConnectorFuture, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::HttpRequest;
use aws_smithy_runtime_api::http::{Response, StatusCode};
use aws_smithy_types::body::SdkBody;
use futures_util::StreamExt as _;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelError, ModelRequest,
};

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
