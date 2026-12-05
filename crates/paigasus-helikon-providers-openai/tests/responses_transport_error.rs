//! Transport-error tests for the Responses stream loop (SMA-892).
//!
//! A raw TCP server sends a chunked HTTP response and then closes the socket
//! without the final `0\r\n\r\n` chunk. The client sees a body error, not a
//! clean end of stream. wiremock cannot do this.

use std::time::Duration;

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_openai::OpenAiModel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The text delta frame. Source: the first `data:` line of
/// `tests/fixtures/responses_delta_after_completed.txt`.
const TURN_START: &str =
    "data: {\"type\":\"response.output_text.delta\",\"sequence_number\":1,\"item_id\":\"msg_01\",\"output_index\":0,\"content_index\":0,\"delta\":\"Hello\"}\n\n";

/// The `response.completed` frame. Source: the second `data:` line of
/// `tests/fixtures/responses_delta_after_completed.txt`.
const TURN_END: &str =
    "data: {\"type\":\"response.completed\",\"sequence_number\":2,\"response\":{\"id\":\"resp_05\",\"object\":\"response\",\"created_at\":1,\"model\":\"gpt-5\",\"output\":[],\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":50,\"input_tokens_details\":{\"cached_tokens\":0},\"output_tokens_details\":{\"reasoning_tokens\":0},\"total_tokens\":60}}}\n\n";

/// Serve one chunk of `payload`, then close the socket with no final chunk.
/// Returns the base URL.
async fn serve_cut_body(payload: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        // Read the request head.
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
        // Read the request body.
        while buf.len() < head_end + content_length {
            let n = sock.read(&mut tmp).await.unwrap();
            assert!(n > 0, "client closed before the request body ended");
            buf.extend_from_slice(&tmp[..n]);
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
            payload.len(),
            payload
        );
        sock.write_all(response.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        // Close with no `0\r\n\r\n` terminator.
        sock.shutdown().await.unwrap();
    });
    format!("http://{addr}")
}

async fn collect(base_url: String) -> Vec<Result<ModelEvent, ModelError>> {
    let model = OpenAiModel::responses("gpt-5")
        .api_key("sk-test")
        .base_url(base_url)
        .build()
        .unwrap();
    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "hi".to_owned(),
        }],
    }];
    tokio::time::timeout(Duration::from_secs(10), async move {
        let mut s = model.invoke(req, CancellationToken::new()).await.unwrap();
        let mut out = Vec::new();
        while let Some(ev) = s.next().await {
            out.push(ev);
        }
        out
    })
    .await
    .expect("the stream did not end within 10 seconds")
}

/// A transport error after `response.completed` must give no `Err` after the `Finish`.
#[tokio::test]
async fn transport_error_after_completed_gives_no_err() {
    let url = serve_cut_body(format!("{TURN_START}{TURN_END}")).await;
    let events = collect(url).await;

    assert!(
        !events.iter().any(|r| r.is_err()),
        "no Err may follow the terminal event, got {events:#?}"
    );
    assert!(
        matches!(
            events.last(),
            Some(Ok(ModelEvent::Finish {
                reason: FinishReason::Stop,
                ..
            }))
        ),
        "the Finish must be the last item, got {events:#?}"
    );
    let finishes = events
        .iter()
        .filter(|r| matches!(r, Ok(ModelEvent::Finish { .. })))
        .count();
    assert_eq!(finishes, 1, "expected exactly one Finish, got {events:#?}");
}

/// Control case: a transport error before `response.completed` still gives a
/// `Transport` error. It proves that the server makes a transport error.
#[tokio::test]
async fn transport_error_before_completed_gives_transport_err() {
    let url = serve_cut_body(TURN_START.to_owned()).await;
    let events = collect(url).await;

    assert!(
        matches!(
            events.first(),
            Some(Ok(ModelEvent::TokenDelta { text })) if text == "Hello"
        ),
        "the TokenDelta must come first, got {events:#?}"
    );
    assert!(
        matches!(events.last(), Some(Err(ModelError::Transport(_)))),
        "expected a final Transport error, got {events:#?}"
    );
}
