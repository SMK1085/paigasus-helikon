//! Shared helpers for the integration tests.
#![allow(dead_code)]

use futures_util::StreamExt;
use paigasus_helikon_core::{
    CancellationToken, ContentPart, Item, Model, ModelError, ModelEvent, ModelRequest,
};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};

/// Install an aws-lc rustls process default when the `rustls-aws-lc` feature is
/// off. Under that feature the body is empty, so the default path runs with no
/// installed provider. `cargo test --no-default-features` (both features off)
/// fails by design, because the tests build without a client.
pub fn install_crypto_provider() {
    #[cfg(not(feature = "rustls-aws-lc"))]
    {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
}

/// A request with one user message, "hi".
pub fn request() -> ModelRequest {
    let mut req = ModelRequest::new();
    req.messages = vec![Item::UserMessage {
        content: vec![ContentPart::Text {
            text: "hi".to_owned(),
        }],
    }];
    req
}

/// Invoke `model` and return the first stream item. An `Err` from `invoke`
/// itself is returned as that item.
pub async fn first_item<M: Model>(model: &M) -> Result<ModelEvent, ModelError> {
    match model.invoke(request(), CancellationToken::new()).await {
        Err(e) => Err(e),
        Ok(mut s) => s.next().await.expect("stream not empty"),
    }
}

/// Accept one connection and read the whole request (head and body).
/// The function borrows the listener, so one server can accept more than
/// one connection.
pub async fn accept_request(listener: &TcpListener) -> TcpStream {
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

/// `body` padded with spaces to exactly `len` bytes. `body` ends with `}`.
/// The spaces go before that last `}`.
pub fn padded_json_body(body: &str, len: usize) -> Vec<u8> {
    let head = &body[..body.len() - 1];
    let pad = len - body.len();
    let padded = format!("{head}{}}}", " ".repeat(pad));
    assert_eq!(padded.len(), len);
    padded.into_bytes()
}
