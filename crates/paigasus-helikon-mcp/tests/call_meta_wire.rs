//! The bytes of `tools/call` on the wire, with and without a `_meta` function.

mod support;

use std::sync::Arc;

use paigasus_helikon_core::Tool;
use paigasus_helikon_mcp::{McpConnectOptions, McpServerHandle};
use rmcp::ServiceExt;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Connect to the fixture server through a relay that keeps a copy of each
/// line that the client writes.
async fn connect_recorded() -> (McpServerHandle, mpsc::UnboundedReceiver<String>) {
    let (client_io, relay_client) = tokio::io::duplex(64 * 1024);
    let (relay_server, server_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        if let Ok(running) = support::FixtureServer.serve(server_io).await {
            let _ = running.waiting().await;
        }
    });

    let (from_client, mut to_client) = tokio::io::split(relay_client);
    let (mut from_server, mut to_server) = tokio::io::split(relay_server);
    let (seen_tx, seen_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(from_client).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let _ = seen_tx.send(line.clone());
            if to_server
                .write_all(format!("{line}\n").as_bytes())
                .await
                .is_err()
            {
                break;
            }
        }
    });
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut from_server, &mut to_client).await;
    });

    let handle = McpServerHandle::connect_transport(client_io, McpConnectOptions::new())
        .await
        .expect("fixture connect failed");
    (handle, seen_rx)
}

/// Call `echo` once and return the `tools/call` line as the client wrote it.
async fn call_line(
    tools: Vec<Arc<dyn Tool<()>>>,
    seen: &mut mpsc::UnboundedReceiver<String>,
) -> String {
    let echo = tools
        .iter()
        .find(|t| t.name() == "echo")
        .expect("echo tool");
    echo.invoke(&support::tool_ctx(), serde_json::json!({"msg": "hi"}))
        .await
        .expect("echo call");
    while let Some(line) = seen.recv().await {
        if line.contains(r#""method":"tools/call""#) {
            return line;
        }
    }
    panic!("no tools/call line");
}

/// The line that version 0.4.13 writes, before the `_meta` function existed.
const PLAIN: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"_meta":{"progressToken":1},"arguments":{"msg":"hi"},"name":"echo"}}"#;

#[tokio::test]
async fn call_without_a_meta_function_keeps_the_same_bytes() {
    let (handle, mut seen) = connect_recorded().await;
    assert_eq!(call_line(handle.tools::<()>(), &mut seen).await, PLAIN);
}

#[tokio::test]
async fn a_function_that_returns_none_keeps_the_same_bytes() {
    let (handle, mut seen) = connect_recorded().await;
    let tools = handle.tools_with_meta::<(), _>(|_| None);
    assert_eq!(call_line(tools, &mut seen).await, PLAIN);
}

#[tokio::test]
async fn a_value_goes_into_meta_next_to_the_progress_token() {
    let (handle, mut seen) = connect_recorded().await;
    let tools = handle.tools_with_meta::<(), _>(|_| {
        // `progressToken` belongs to the client library: its value wins.
        serde_json::json!({"io.paigasus/delegation": "tok-1", "progressToken": 999})
            .as_object()
            .cloned()
    });
    let line: serde_json::Value = serde_json::from_str(&call_line(tools, &mut seen).await).unwrap();
    assert_eq!(
        line["params"],
        serde_json::json!({
            "_meta": {"io.paigasus/delegation": "tok-1", "progressToken": 1},
            "arguments": {"msg": "hi"},
            "name": "echo",
        })
    );
}
