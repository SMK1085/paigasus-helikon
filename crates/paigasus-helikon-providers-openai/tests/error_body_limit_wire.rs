//! Wire tests for the bounded read of every error body (SMA-916).
//!
//! The adapter reads the body of each non-2xx, non-5xx status with a time
//! limit (2 s) and a size limit (16 KiB). A stalled, cut or large body gives
//! an error of the status, not a hang and not `Transport`. The raw-socket
//! tests send a slow, stalled or cut body, which wiremock cannot do.
//!
//! Provenance: HAND-AUTHORED. The bodies follow the error object that the
//! OpenAI API documents. No live capture is involved.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use paigasus_helikon_core::{CancellationToken, Model, ModelError};
use paigasus_helikon_providers_openai::OpenAiModel;
use paigasus_helikon_runtime_tokio::{RetryPolicy, RetryingModel};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;
use common::{accept_request, first_item, padded_json_body, request};

/// A body with the code `context_length_exceeded`.
const CONTEXT_BODY: &str = r#"{"error":{"message":"too long","type":"invalid_request_error","param":null,"code":"context_length_exceeded"}}"#;

/// The size limit of the error body read in the adapter (16 KiB).
const LIMIT: usize = 16 * 1024;

fn chat(base_url: String) -> OpenAiModel {
    OpenAiModel::chat("gpt-4o")
        .api_key("sk-test")
        .base_url(base_url)
        .build()
        .unwrap()
}

fn responses(base_url: String) -> OpenAiModel {
    OpenAiModel::responses("gpt-4o")
        .api_key("sk-test")
        .base_url(base_url)
        .build()
        .unwrap()
}

/// Start a server that sends the head of `status_line` with
/// `content-length: 4096`, 40 body bytes, and then holds the socket for 30 s.
async fn stall_server(status_line: &'static str) -> String {
    stall_server_signalled(status_line, None).await
}

/// Like `stall_server`. It sends on `sent` after the headers and the partial
/// body are written.
async fn stall_server_signalled(
    status_line: &'static str,
    sent: Option<tokio::sync::oneshot::Sender<()>>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(&listener).await;
        let head = format!(
            "HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\ncontent-length: 4096\r\n\r\n"
        );
        sock.write_all(head.as_bytes()).await.unwrap();
        sock.write_all(&CONTEXT_BODY.as_bytes()[..40])
            .await
            .unwrap();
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

fn assert_not_read_400(e: &ModelError) {
    assert_rejected(
        e,
        400,
        "openai error response body not read (status 400 Bad Request, timeout)",
    );
}

/// Assert a `Rejected` error with an empty type.
fn assert_rejected(e: &ModelError, status: u16, expected: &str) {
    match e {
        ModelError::Rejected {
            status: got,
            error_type,
            message,
        } => {
            assert_eq!(*got, status);
            assert_eq!(error_type, "");
            assert_eq!(message, expected);
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[tokio::test]
async fn stalled_400_body_gives_rejected() {
    let base = stall_server("400 Bad Request").await;
    let e = timed_error(&chat(base)).await;
    assert_not_read_400(&e);
}

#[tokio::test]
async fn stalled_401_and_403_bodies_give_rejected() {
    let base = stall_server("401 Unauthorized").await;
    let e = timed_error(&chat(base)).await;
    assert_rejected(
        &e,
        401,
        "openai http 401 Unauthorized: error body not read (timeout)",
    );

    let base = stall_server("403 Forbidden").await;
    let e = timed_error(&chat(base)).await;
    assert_rejected(
        &e,
        403,
        "openai http 403 Forbidden: error body not read (timeout)",
    );
}

#[tokio::test]
async fn stalled_400_on_the_responses_api() {
    let base = stall_server("400 Bad Request").await;
    let e = timed_error(&responses(base)).await;
    assert_not_read_400(&e);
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
        let bytes = CONTEXT_BODY.as_bytes();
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
    let e = timed_error(&chat(format!("http://{addr}"))).await;
    assert_not_read_400(&e);
}

/// Serve a 400 with `content-length: 4096`, send 40 bytes, and close.
async fn cut_server(accepts: Arc<AtomicUsize>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let mut sock = accept_request(&listener).await;
            accepts.fetch_add(1, Ordering::SeqCst);
            sock.write_all(
                b"HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: 4096\r\n\r\n",
            )
            .await
            .unwrap();
            sock.write_all(&CONTEXT_BODY.as_bytes()[..40])
                .await
                .unwrap();
            sock.flush().await.unwrap();
            sock.shutdown().await.unwrap();
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn cut_400_body_gives_rejected() {
    let base = cut_server(Arc::new(AtomicUsize::new(0))).await;
    let e = tokio::time::timeout(Duration::from_secs(10), first_item(&chat(base)))
        .await
        .expect("no result within 10 seconds")
        .expect_err("a 400 gives an Err");
    assert_rejected(
        &e,
        400,
        "openai error response body not read (status 400 Bad Request, read_error)",
    );
}

#[tokio::test]
async fn cut_400_body_is_not_retried() {
    let accepts = Arc::new(AtomicUsize::new(0));
    let base = cut_server(accepts.clone()).await;
    let policy = RetryPolicy::new()
        .max_attempts(3)
        .base_delay(Duration::from_millis(1))
        .jitter(false);
    let retrying = RetryingModel::new(chat(base), policy);
    let e = tokio::time::timeout(Duration::from_secs(10), first_item(&retrying))
        .await
        .expect("no result within 10 seconds")
        .expect_err("a 400 gives an Err");
    assert!(
        matches!(e, ModelError::Rejected { status: 400, .. }),
        "got {e:?}"
    );
    assert_eq!(accepts.load(Ordering::SeqCst), 1);
}

async fn wiremock_400(body: Vec<u8>) -> (MockServer, OpenAiModel) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_raw(body, "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    let model = chat(server.uri());
    (server, model)
}

#[tokio::test]
async fn body_over_the_limit_loses_its_code() {
    let (_server, model) = wiremock_400(padded_json_body(CONTEXT_BODY, LIMIT + 1)).await;
    let e = first_item(&model).await.expect_err("a 400 gives an Err");
    assert_rejected(
        &e,
        400,
        "openai error response body not read (status 400 Bad Request, too_large)",
    );
}

/// Control: a body of exactly the limit is read whole.
#[tokio::test]
async fn body_at_the_limit_keeps_its_code() {
    let (_server, model) = wiremock_400(padded_json_body(CONTEXT_BODY, LIMIT)).await;
    let e = first_item(&model).await.expect_err("a 400 gives an Err");
    assert!(matches!(e, ModelError::ContextLengthExceeded), "got {e:?}");
}

/// Control: a chunked body in small parts is read whole.
#[tokio::test]
async fn chunked_400_body_keeps_its_code() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(&listener).await;
        sock.write_all(
            b"HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n",
        )
        .await
        .unwrap();
        sock.flush().await.unwrap();
        let bytes = CONTEXT_BODY.as_bytes();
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
        first_item(&chat(format!("http://{addr}"))),
    )
    .await
    .expect("no result within 10 seconds")
    .expect_err("a 400 gives an Err");
    assert!(matches!(e, ModelError::ContextLengthExceeded), "got {e:?}");
}

/// A cancel ends the stream while the body read is stalled.
///
/// The server signals after it wrote the headers and the partial body. The
/// cancel comes 200 ms after that signal. Without a working cancel, the read
/// runs to the 2 s limit and the stream then gives an `Err` item. So the
/// assertion "the stream ends with no item" is enough, and it needs no
/// timing limit beyond the outer 20 s.
#[tokio::test]
async fn cancel_stops_a_stalled_body_read() {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let base = stall_server_signalled("400 Bad Request", Some(tx)).await;
    let model = chat(base);
    let token = CancellationToken::new();
    let canceller = token.clone();
    tokio::spawn(async move {
        let _ = rx.await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        canceller.cancel();
    });
    let item = tokio::time::timeout(Duration::from_secs(20), async {
        match model.invoke(request(), token).await {
            Err(e) => Some(Err(e)),
            Ok(mut s) => s.next().await,
        }
    })
    .await
    .expect("no result within 20 seconds");
    assert!(item.is_none(), "expected no item, got {item:?}");
}
