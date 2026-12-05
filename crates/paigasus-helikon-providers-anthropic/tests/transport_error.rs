//! Transport-error tests for the Anthropic stream loop (SMA-891).
//!
//! A raw TCP server sends a chunked HTTP response and then closes the socket
//! without the final `0\r\n\r\n` chunk. The client sees a body error, not a
//! clean end of stream. wiremock cannot do this.

mod common;

use std::time::Duration;

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, FinishReason, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use paigasus_helikon_providers_anthropic::AnthropicModel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// SSE frames of a text turn up to and including the text delta.
const TURN_START: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_891c\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-sonnet-4-6\",\"stop_reason\":null,\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0,\"output_tokens\":0}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
);

/// The rest of the turn, through `message_stop`.
const TURN_END: &str = concat!(
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":5}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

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
    common::install_crypto_provider();
    let model = AnthropicModel::messages("claude-sonnet-4-6")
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

/// A transport error after `message_stop` must give no `Err` after the `Finish`.
#[tokio::test]
async fn transport_error_after_message_stop_gives_no_err() {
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

/// Control case: a transport error before `message_stop` still gives a
/// `Transport` error. It proves that the server makes a transport error.
#[tokio::test]
async fn transport_error_before_message_stop_gives_transport_err() {
    let url = serve_cut_body(TURN_START.to_owned()).await;
    let events = collect(url).await;

    assert!(
        events
            .iter()
            .any(|r| matches!(r, Ok(ModelEvent::TokenDelta { text }) if text == "Hello")),
        "expected the Hello token before the error, got {events:#?}"
    );
    assert!(
        matches!(events.last(), Some(Err(ModelError::Transport(_)))),
        "expected a trailing Transport error, got {events:#?}"
    );
}
