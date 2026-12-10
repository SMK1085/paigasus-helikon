//! Wire tests for account-limit errors on the HTTP path (SMA-914).
//!
//! An HTTP 429 with an account-limit code gives `QuotaExceeded`. Any other
//! 429 gives `RateLimited`. The adapter reads a 429 body with a time limit
//! and a size limit. The raw-socket tests send a slow body and a stalled
//! body, which wiremock cannot do.
//!
//! Provenance: HAND-AUTHORED. No account without credit is available for a
//! live capture (spec section 9). The quota body follows the error object
//! that the OpenAI API documents for `insufficient_quota`.

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_openai::OpenAiModel;
use paigasus_helikon_runtime_tokio::{RetryPolicy, RetryingModel};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The quota body. HAND-AUTHORED after the OpenAI error object.
const QUOTA_BODY: &str = r#"{"error":{"message":"You exceeded your current quota","type":"insufficient_quota","param":null,"code":"insufficient_quota"}}"#;

/// The message of `QUOTA_BODY`.
const QUOTA_MESSAGE: &str = "You exceeded your current quota";

/// The size limit of the 429 body read in the adapter (16 KiB).
const LIMIT: usize = 16 * 1024;

fn request() -> ModelRequest {
    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "hi".to_owned(),
        }],
    }];
    req
}

fn model(base_url: String) -> OpenAiModel {
    OpenAiModel::chat("gpt-4o")
        .api_key("sk-test")
        .base_url(base_url)
        .build()
        .unwrap()
}

/// Invoke `model` and return the first stream item. An `Err` from `invoke`
/// itself is returned as that item.
async fn first_item<M: Model>(model: &M) -> Result<ModelEvent, ModelError> {
    match model.invoke(request(), CancellationToken::new()).await {
        Err(e) => Err(e),
        Ok(mut s) => s.next().await.expect("stream not empty"),
    }
}

/// Serve one response with `status`, `body` and an optional `Retry-After`.
async fn serve(status: u16, body: &[u8], retry_after: Option<&str>) -> MockServer {
    let server = MockServer::start().await;
    let mut template =
        ResponseTemplate::new(status).set_body_raw(body.to_vec(), "application/json");
    if let Some(value) = retry_after {
        template = template.insert_header("retry-after", value);
    }
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(template)
        .expect(1)
        .mount(&server)
        .await;
    server
}

async fn first_item_from(status: u16, body: &[u8], retry_after: Option<&str>) -> ModelError {
    let server = serve(status, body, retry_after).await;
    match first_item(&model(server.uri())).await {
        Err(e) => e,
        Ok(ev) => panic!("expected an Err, got {ev:?}"),
    }
}

fn assert_quota(e: &ModelError, expected: &str) {
    match e {
        ModelError::QuotaExceeded { message } => assert_eq!(message, expected),
        other => panic!("expected QuotaExceeded, got {other:?}"),
    }
}

fn assert_rate_limited(e: &ModelError, expected: Option<u64>) {
    match e {
        ModelError::RateLimited { retry_after_ms } => assert_eq!(*retry_after_ms, expected),
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

#[tokio::test]
async fn quota_429_gives_quota_exceeded() {
    let e = first_item_from(429, QUOTA_BODY.as_bytes(), None).await;
    assert_quota(&e, QUOTA_MESSAGE);
}

#[tokio::test]
async fn billing_not_active_429_gives_quota_exceeded() {
    let body = br#"{"error":{"message":"Your account is not active","type":"billing_not_active","param":null,"code":"billing_not_active"}}"#;
    let e = first_item_from(429, body, None).await;
    assert_quota(&e, "Your account is not active");
}

#[tokio::test]
async fn integer_code_quota_429_gives_quota_exceeded() {
    let body = br#"{"error":{"message":"quota","type":"insufficient_quota","code":429}}"#;
    let e = first_item_from(429, body, None).await;
    assert_quota(&e, "quota");
}

#[tokio::test]
async fn rate_limit_429_keeps_retry_after() {
    let body = br#"{"error":{"message":"slow down","type":"requests","param":null,"code":"rate_limit_exceeded"}}"#;
    let e = first_item_from(429, body, Some("3")).await;
    assert_rate_limited(&e, Some(3000));
}

#[tokio::test]
async fn non_json_429_is_rate_limited() {
    let e = first_item_from(429, b"<html>slow down</html>", None).await;
    assert_rate_limited(&e, None);
}

#[tokio::test]
async fn empty_429_body_keeps_retry_after() {
    let e = first_item_from(429, b"", Some("5")).await;
    assert_rate_limited(&e, Some(5000));
}

/// `QUOTA_BODY` padded with spaces inside the JSON to exactly `len` bytes.
fn padded_quota_body(len: usize) -> Vec<u8> {
    let head = &QUOTA_BODY[..QUOTA_BODY.len() - 1];
    let pad = len - QUOTA_BODY.len();
    let body = format!("{head}{}}}", " ".repeat(pad));
    assert_eq!(body.len(), len);
    body.into_bytes()
}

/// The size limit: a body of exactly 16 384 bytes is read, a body of
/// 16 385 bytes is not.
#[tokio::test]
async fn body_at_limit_is_read_and_one_byte_more_is_not() {
    let at = padded_quota_body(LIMIT);
    assert_eq!(at.len(), 16_384);
    let e = first_item_from(429, &at, None).await;
    assert_quota(&e, QUOTA_MESSAGE);

    let over = padded_quota_body(LIMIT + 1);
    assert_eq!(over.len(), 16_385);
    let e = first_item_from(429, &over, None).await;
    assert_rate_limited(&e, None);
}

/// Accept one connection and read the whole request (head and body).
/// Source: the request read of `tests/responses_transport_error.rs`.
async fn accept_request(listener: TcpListener) -> TcpStream {
    let (mut sock, _) = listener.accept().await.unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        let n = sock.read(&mut tmp).await.unwrap();
        assert!(n > 0, "client closed before the request head ended");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    let content_length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .map(|v| v.trim().parse().unwrap())
        .unwrap_or(0);
    while buf.len() < head_end + content_length {
        let n = sock.read(&mut tmp).await.unwrap();
        assert!(n > 0, "client closed before the request body ended");
        buf.extend_from_slice(&tmp[..n]);
    }
    sock
}

/// A chunked quota body in 1-byte to 8-byte chunks is read whole.
#[tokio::test]
async fn chunked_quota_body_is_read_whole() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(listener).await;
        sock.write_all(
            b"HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n",
        )
        .await
        .unwrap();
        sock.flush().await.unwrap();
        let bytes = QUOTA_BODY.as_bytes();
        let mut start = 0;
        let mut size = 1;
        while start < bytes.len() {
            let end = (start + size).min(bytes.len());
            let mut chunk = format!("{:x}\r\n", end - start).into_bytes();
            chunk.extend_from_slice(&bytes[start..end]);
            chunk.extend_from_slice(b"\r\n");
            sock.write_all(&chunk).await.unwrap();
            sock.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
            start = end;
            size = size % 8 + 1;
        }
        sock.write_all(b"0\r\n\r\n").await.unwrap();
        sock.flush().await.unwrap();
    });
    let e = tokio::time::timeout(
        Duration::from_secs(10),
        first_item(&model(format!("http://{addr}"))),
    )
    .await
    .expect("no result within 10 seconds")
    .expect_err("a 429 gives an Err");
    assert_quota(&e, QUOTA_MESSAGE);
}

/// A stalled 429 body gives `RateLimited` after the time limit, not a hang.
#[tokio::test]
async fn stalled_quota_body_falls_back_fast() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(listener).await;
        sock.write_all(
            b"HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\ncontent-length: 4096\r\n\r\n",
        )
        .await
        .unwrap();
        sock.write_all(&QUOTA_BODY.as_bytes()[..40]).await.unwrap();
        sock.flush().await.unwrap();
        // Hold the socket open. The body never ends.
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(sock);
    });
    let started = Instant::now();
    let e = tokio::time::timeout(
        Duration::from_secs(20),
        first_item(&model(format!("http://{addr}"))),
    )
    .await
    .expect("no result within 20 seconds")
    .expect_err("a 429 gives an Err");
    let elapsed = started.elapsed();
    assert_rate_limited(&e, None);
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
}

/// A stalled 402 body gives `QuotaExceeded` after the time limit, not a
/// `Transport` error and not a hang.
#[tokio::test]
async fn stalled_payment_required_body_gives_quota_exceeded() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(listener).await;
        sock.write_all(
            b"HTTP/1.1 402 Payment Required\r\ncontent-type: application/json\r\ncontent-length: 4096\r\n\r\n",
        )
        .await
        .unwrap();
        sock.write_all(&QUOTA_BODY.as_bytes()[..40]).await.unwrap();
        sock.flush().await.unwrap();
        // Hold the socket open. The body never ends.
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(sock);
    });
    let started = Instant::now();
    let e = tokio::time::timeout(
        Duration::from_secs(20),
        first_item(&model(format!("http://{addr}"))),
    )
    .await
    .expect("no result within 20 seconds")
    .expect_err("a 402 gives an Err");
    let elapsed = started.elapsed();
    assert_quota(&e, "openai http 402 payment required");
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
}

/// HTTP 402 gives `QuotaExceeded` for a JSON body and for a non-JSON body.
#[tokio::test]
async fn payment_required_402_gives_quota_exceeded() {
    let e = first_item_from(
        402,
        br#"{"error":{"message":"Insufficient credits","code":402}}"#,
        None,
    )
    .await;
    assert_quota(&e, "Insufficient credits");

    let e = first_item_from(402, b"<html>payment required</html>", None).await;
    assert_quota(&e, "openai http 402 payment required");
}

fn retry_policy() -> RetryPolicy {
    RetryPolicy::new()
        .max_attempts(3)
        .base_delay(Duration::from_millis(1))
        .jitter(false)
}

/// `RetryingModel` sends one request for a quota error.
#[tokio::test]
async fn insufficient_quota_is_not_retried_by_retrying_model() {
    let server = serve(429, QUOTA_BODY.as_bytes(), Some("1")).await;
    let retrying = RetryingModel::new(model(server.uri()), retry_policy());
    let e = first_item(&retrying).await.expect_err("a 429 gives an Err");
    assert_quota(&e, QUOTA_MESSAGE);
    // The `MockServer` drop checks the call count (`expect(1)`).
}

/// Control for the test above: a rate limit makes three requests, so the
/// `expect(1)` there can fail.
#[tokio::test]
async fn rate_limit_is_retried_by_retrying_model() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "0")
                .set_body_raw(
                    br#"{"error":{"message":"slow down","type":"requests","param":null,"code":"rate_limit_exceeded"}}"#.to_vec(),
                    "application/json",
                ),
        )
        .expect(3)
        .mount(&server)
        .await;
    let retrying = RetryingModel::new(model(server.uri()), retry_policy());
    let e = first_item(&retrying).await.expect_err("a 429 gives an Err");
    assert!(matches!(e, ModelError::RateLimited { .. }), "got {e:?}");
}
