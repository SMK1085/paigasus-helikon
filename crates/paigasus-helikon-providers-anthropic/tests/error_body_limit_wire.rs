//! Wire tests for the bounded read of every error body (SMA-939).
//!
//! The adapter reads the body of each non-2xx status with a time limit (2 s)
//! and a size limit (16 KiB). A stalled, cut or large body gives an error of
//! the status, not a hang and not `Transport`. The raw-socket tests send a
//! slow, stalled or cut body, which wiremock cannot do.
//!
//! Provenance: HAND-AUTHORED. The bodies follow the error object that the
//! Anthropic API documents, `{"type":"error","error":{"type":..,"message":..}}`.
//! The rejection message is the text that the SMA-848 probe recorded. No live
//! capture is involved.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelError, ModelRequest, ResponseFormat,
};
use paigasus_helikon_providers_anthropic::AnthropicModel;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;
use common::{accept_request, first_item, padded_json_body, request};

/// A 400 body that the adapter maps to `QuotaExceeded`.
const CREDIT_BODY: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#;

/// A body with the error type `billing_error`.
const BILLING_BODY: &str =
    r#"{"type":"error","error":{"type":"billing_error","message":"no credit"}}"#;

/// The rejection of a forced tool choice. The message text is the one that
/// the SMA-848 probe recorded.
const REJECTION_BODY: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"tool_choice: type \"tool\" and \"any\" are not supported for this model."}}"#;

/// The size limit of the error body read in the adapter (16 KiB).
const LIMIT: usize = 16 * 1024;

fn model(base_url: String) -> AnthropicModel {
    common::install_crypto_provider();
    AnthropicModel::messages("claude-sonnet-4-6")
        .api_key("sk-test")
        .base_url(base_url)
        .build()
        .unwrap()
}

/// Start a server that sends the head of `status_line` with
/// `content-length: 4096`, the `extra_headers`, 40 body bytes, and then holds
/// the socket for 30 s. Each line of `extra_headers` ends with `\r\n`.
async fn stall_server(status_line: &'static str, extra_headers: &'static str) -> String {
    stall_server_signalled(status_line, extra_headers, None).await
}

/// Like `stall_server`. It sends on `sent` after the headers and the partial
/// body are written.
async fn stall_server_signalled(
    status_line: &'static str,
    extra_headers: &'static str,
    sent: Option<tokio::sync::oneshot::Sender<()>>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(&listener).await;
        let head = format!(
            "HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\n{extra_headers}content-length: 4096\r\n\r\n"
        );
        sock.write_all(head.as_bytes()).await.unwrap();
        sock.write_all(&CREDIT_BODY.as_bytes()[..40]).await.unwrap();
        sock.flush().await.unwrap();
        if let Some(tx) = sent {
            let _ = tx.send(());
        }
        // Hold the socket open. The body never ends.
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(sock);
    });
    format!("http://{addr}")
}

/// Run `first_item` with an outer limit of 20 s. Assert it returns in under
/// 10 s and gives an `Err`.
async fn timed_error(model: &impl Model) -> ModelError {
    let started = Instant::now();
    let e = tokio::time::timeout(Duration::from_secs(20), first_item(model))
        .await
        .expect("no result within 20 seconds")
        .expect_err("an error status gives an Err");
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
    e
}

/// Assert `Rejected` with `status`, an empty type, and a message that holds `needle`.
fn assert_rejected(e: &ModelError, want_status: u16, needle: &str) {
    match e {
        ModelError::Rejected {
            status,
            error_type,
            message,
        } => {
            assert_eq!(*status, want_status);
            assert_eq!(error_type, "");
            assert!(message.contains(needle), "{message}");
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[tokio::test]
async fn stalled_bodies_map_from_the_status() {
    for status_line in ["400 Bad Request", "403 Forbidden"] {
        let status: u16 = status_line[..3].parse().unwrap();
        let base = stall_server(status_line, "").await;
        let e = timed_error(&model(base)).await;
        assert_rejected(
            &e,
            status,
            &format!("error body not read (http {status}, timeout)"),
        );
    }
    let base = stall_server("503 Service Unavailable", "").await;
    let e = timed_error(&model(base)).await;
    assert!(matches!(e, ModelError::Unavailable), "got {e:?}");
}

#[tokio::test]
async fn stalled_429_keeps_retry_after() {
    let base = stall_server("429 Too Many Requests", "retry-after: 7\r\n").await;
    let e = timed_error(&model(base)).await;
    match e {
        ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, Some(7000)),
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

/// A body that arrives one byte each 500 ms stops at the time limit.
#[tokio::test]
async fn trickled_400_body_stops_at_the_time_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(&listener).await;
        sock.write_all(
            b"HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 4096\r\n\r\n",
        )
        .await
        .unwrap();
        let started = Instant::now();
        let bytes = CREDIT_BODY.as_bytes();
        let mut i = 0;
        while started.elapsed() < Duration::from_secs(30) {
            if sock
                .write_all(&bytes[i % bytes.len()..][..1])
                .await
                .is_err()
                || sock.flush().await.is_err()
            {
                return;
            }
            i += 1;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    let e = timed_error(&model(format!("http://{addr}"))).await;
    assert_rejected(&e, 400, "timeout");
}

/// Serve a 400 with `content-length: 4096`, send 40 bytes, and close.
async fn cut_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(&listener).await;
        sock.write_all(
            b"HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 4096\r\n\r\n",
        )
        .await
        .unwrap();
        sock.write_all(&CREDIT_BODY.as_bytes()[..40]).await.unwrap();
        sock.flush().await.unwrap();
        sock.shutdown().await.unwrap();
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn cut_400_body_names_read_error() {
    let base = cut_server().await;
    let e = tokio::time::timeout(Duration::from_secs(10), first_item(&model(base)))
        .await
        .expect("no result within 10 seconds")
        .expect_err("a 400 gives an Err");
    assert_rejected(&e, 400, "read_error");
}

async fn wiremock_status(status: u16, body: Vec<u8>) -> (MockServer, AnthropicModel) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(status).set_body_raw(body, "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    let m = model(server.uri());
    (server, m)
}

#[tokio::test]
async fn body_over_the_limit_gives_the_status_result() {
    let (_server, m) = wiremock_status(400, padded_json_body(CREDIT_BODY, LIMIT + 1)).await;
    let e = first_item(&m).await.expect_err("a 400 gives an Err");
    assert_rejected(&e, 400, "too_large");
}

/// Control: a body of exactly the limit is read whole.
#[tokio::test]
async fn body_at_the_limit_keeps_its_variant() {
    let (_server, m) = wiremock_status(400, padded_json_body(CREDIT_BODY, LIMIT)).await;
    let e = first_item(&m).await.expect_err("a 400 gives an Err");
    assert!(matches!(e, ModelError::QuotaExceeded { .. }), "got {e:?}");
}

/// A chunked body with no end stops at the size limit.
#[tokio::test]
async fn chunked_body_over_the_limit_stops() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(&listener).await;
        sock.write_all(
            b"HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n",
        )
        .await
        .unwrap();
        let mut chunk = b"400\r\n".to_vec();
        chunk.extend_from_slice(&[b' '; 1024]);
        chunk.extend_from_slice(b"\r\n");
        let started = Instant::now();
        // Send 1 KiB chunks until the client closes the socket.
        while started.elapsed() < Duration::from_secs(30) {
            if sock.write_all(&chunk).await.is_err() || sock.flush().await.is_err() {
                return;
            }
        }
    });
    let e = timed_error(&model(format!("http://{addr}"))).await;
    assert_rejected(&e, 400, "too_large");
}

/// Control: a `billing_error` in a 5xx body stays `QuotaExceeded`.
#[tokio::test]
async fn billing_error_in_a_5xx_body_is_quota_exceeded() {
    let (_server, m) = wiremock_status(500, BILLING_BODY.as_bytes().to_vec()).await;
    let e = first_item(&m).await.expect_err("a 500 gives an Err");
    match e {
        ModelError::QuotaExceeded { message } => assert_eq!(message, "no credit"),
        other => panic!("expected QuotaExceeded, got {other:?}"),
    }
}

/// Control: a cancel ends the stream while the body read is stalled.
///
/// The server signals after it wrote the headers and the partial body. The
/// cancel comes 200 ms after that signal. Without a working cancel, the read
/// runs to the 2 s limit and the stream then gives an `Err` item.
#[tokio::test]
async fn cancel_stops_a_stalled_body_read() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let base = stall_server_signalled("400 Bad Request", "", Some(tx)).await;
    let m = model(base);
    let token = CancellationToken::new();
    let canceller = token.clone();
    tokio::spawn(async move {
        let _ = rx.await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        canceller.cancel();
    });
    let item = tokio::time::timeout(Duration::from_secs(20), async {
        match m.invoke(request(), token).await {
            Err(e) => Some(Err(e)),
            Ok(mut s) => s.next().await,
        }
    })
    .await
    .expect("no result within 20 seconds");
    assert!(item.is_none(), "expected no item, got {item:?}");
}

/// A request with a JSON-schema response format. It sends a forced tool
/// choice on a model with no static rule.
fn forced_request() -> ModelRequest {
    let mut r = ModelRequest::new();
    r.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "Give me a Person.".to_owned(),
        }],
    }];
    r.model_settings.response_format = Some(ResponseFormat::JsonSchema {
        name: "Person".to_owned(),
        schema: serde_json::json!({"type": "object", "properties": {"name": {"type": "string"}}}),
        strict: true,
    });
    r
}

async fn first_error(m: &AnthropicModel, req: ModelRequest) -> ModelError {
    let item = tokio::time::timeout(Duration::from_secs(20), async {
        match m.invoke(req, CancellationToken::new()).await {
            Err(e) => Some(Err(e)),
            Ok(mut s) => s.next().await,
        }
    })
    .await
    .expect("no result within 20 seconds");
    item.expect("stream not empty").expect_err("an Err item")
}

/// A rejection body over the limit is not a forced-choice rejection, so the
/// adapter sends no second request.
#[tokio::test]
async fn oversize_rejection_sends_no_second_request() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(400).set_body_raw(
            padded_json_body(REJECTION_BODY, LIMIT + 1),
            "application/json",
        ))
        .mount(&server)
        .await;
    let m = model(server.uri());
    let e = first_error(&m, forced_request()).await;
    assert_rejected(&e, 400, "too_large");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// The first read gives the complete rejection. The second request has a
/// stalled body. Each read has its own limit, so the second one is bounded.
#[tokio::test]
async fn stalled_second_body_after_a_rejection_is_bounded() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepts = Arc::new(AtomicUsize::new(0));
    let counter = accepts.clone();
    tokio::spawn(async move {
        let mut sock = accept_request(&listener).await;
        counter.fetch_add(1, Ordering::SeqCst);
        let head = format!(
            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
            REJECTION_BODY.len()
        );
        sock.write_all(head.as_bytes()).await.unwrap();
        sock.write_all(REJECTION_BODY.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        drop(sock);

        let mut sock = accept_request(&listener).await;
        counter.fetch_add(1, Ordering::SeqCst);
        sock.write_all(
            b"HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ncontent-length: 4096\r\n\r\n",
        )
        .await
        .unwrap();
        sock.write_all(&CREDIT_BODY.as_bytes()[..40]).await.unwrap();
        sock.flush().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(sock);
    });
    let m = model(format!("http://{addr}"));
    let started = Instant::now();
    let e = first_error(&m, forced_request()).await;
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_rejected(&e, 403, "timeout");
    assert_eq!(accepts.load(Ordering::SeqCst), 2);
}
