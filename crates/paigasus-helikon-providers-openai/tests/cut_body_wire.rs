//! A Chat Completions response body that is cut after the last data chunk
//! (SMA-898).
//!
//! A raw TCP server sends a chunked HTTP response. With `End::Cut`, it closes
//! the socket without the final `0\r\n\r\n` chunk, so the client sees a body
//! error. wiremock cannot do this.
//!
//! Each wire body in this file is HAND-AUTHORED, not captured (SMA-898).

use std::cell::RefCell;
use std::sync::Once;
use std::time::Duration;

use futures_util::StreamExt;
use paigasus_helikon_core::{CancellationToken, FinishReason, Model, ModelError, ModelEvent};
use paigasus_helikon_providers_openai::OpenAiModel;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

mod common;
use common::{accept_request, request};

/// A text chunk. HAND-AUTHORED, not captured (SMA-898).
const TEXT: &str = concat!(
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"}}]}\n\n",
);

/// A chunk with `finish_reason: "stop"`. HAND-AUTHORED, not captured (SMA-898).
const STOP: &str = concat!(
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
);

/// The usage chunk. HAND-AUTHORED, not captured (SMA-898).
const USAGE: &str = concat!(
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
);

/// A tool call with no `arguments` fragment, so the translator keeps the name
/// until `finish()`. HAND-AUTHORED, not captured (SMA-898). It is
/// `NAME_ONLY_TOOL_CALL_BODY` of `cancellation.rs` without the `[DONE]` frame.
const NAME_ONLY_TOOL_CALL: &str = concat!(
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",",
    "\"type\":\"function\",\"function\":{\"name\":\"get_current_time\"}}]},",
    "\"finish_reason\":null}]}\n\n",
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",",
    "\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
);

/// How the server ends the chunked body.
#[derive(Debug, Clone, Copy)]
enum End {
    /// Close the socket with no final chunk.
    Cut,
    /// Send the final chunk first.
    Clean,
    /// Send nothing more, and keep the socket open.
    Stall,
}

/// Serve one chunk of `payload`, then end the body as `end` says. Returns the
/// base URL.
async fn serve(payload: Vec<u8>, end: End) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut sock = accept_request(&listener).await;
        let mut response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n",
            payload.len()
        )
        .into_bytes();
        response.extend_from_slice(&payload);
        response.extend_from_slice(b"\r\n");
        if matches!(end, End::Clean) {
            response.extend_from_slice(b"0\r\n\r\n");
        }
        sock.write_all(&response).await.unwrap();
        sock.flush().await.unwrap();
        if matches!(end, End::Stall) {
            // The task holds `sock` until the test runtime stops.
            std::future::pending::<()>().await;
        }
        sock.shutdown().await.unwrap();
    });
    format!("http://{addr}")
}

fn model(base_url: String, client: reqwest::Client) -> OpenAiModel {
    OpenAiModel::chat("gpt-4o")
        .api_key("sk-test")
        .base_url(base_url)
        .http_client(client)
        .build()
        .unwrap()
}

async fn collect_from(model: OpenAiModel) -> Vec<Result<ModelEvent, ModelError>> {
    let req = request();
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

async fn collect(base_url: String) -> Vec<Result<ModelEvent, ModelError>> {
    collect_from(model(base_url, reqwest::Client::new())).await
}

async fn run(parts: &[&str], end: End) -> Vec<Result<ModelEvent, ModelError>> {
    collect(serve(parts.concat().into_bytes(), end).await).await
}

thread_local! {
    /// The log lines of this thread that come from a `paigasus` target.
    static LINES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Records each `paigasus` event into [`LINES`] of the thread that emits it.
/// Other crates log the server address, which is not a subject of this test.
struct LineCapture;

struct FieldSink(String);

impl tracing::field::Visit for FieldSink {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, "{}={:?};", field.name(), value);
    }
}

impl<S: tracing::Subscriber> Layer<S> for LineCapture {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        if !meta.target().starts_with("paigasus") {
            return;
        }
        let mut sink = FieldSink(format!("level={};target={};", meta.level(), meta.target()));
        event.record(&mut sink);
        let _ = LINES.try_with(|lines| lines.borrow_mut().push(sink.0));
    }
}

/// Start the capture of the log lines of this thread. The default
/// current-thread runtime runs the whole test on one thread.
fn capture_lines() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(LineCapture))
            .expect("no other test of this binary sets a subscriber");
    });
    tracing::callsite::rebuild_interest_cache();
    LINES.with(|lines| lines.borrow_mut().clear());
}

/// No `Err`, and exactly one `Finish` with `reason`, as the last item.
fn assert_finish(events: &[Result<ModelEvent, ModelError>], reason: FinishReason) {
    assert!(events.iter().all(Result::is_ok), "got {events:#?}");
    let finishes = events
        .iter()
        .filter(|e| matches!(e, Ok(ModelEvent::Finish { .. })))
        .count();
    assert_eq!(finishes, 1, "got {events:#?}");
    assert!(
        matches!(events.last(), Some(Ok(ModelEvent::Finish { reason: r })) if *r == reason),
        "expected a last Finish({reason:?}), got {events:#?}"
    );
}

/// A last `Transport` error, and no `Finish`.
fn assert_cut_error(events: &[Result<ModelEvent, ModelError>]) {
    assert!(
        matches!(events.last(), Some(Err(ModelError::Transport(_)))),
        "expected a last Transport error, got {events:#?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::Finish { .. }))),
        "got {events:#?}"
    );
}

/// Exactly one WARN line: the cut line of the Chat driver, with `kind`. No
/// line has the server address or the error text.
fn assert_cut_warn(kind: &str) {
    let lines = LINES.with(|lines| lines.borrow().clone());
    let warns: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("level=WARN;"))
        .collect();
    assert_eq!(warns.len(), 1, "got {lines:#?}");
    assert!(
        warns[0].contains("target=paigasus::openai::chat;"),
        "got {lines:#?}"
    );
    assert!(
        warns[0].contains("message=response body cut after a complete turn;"),
        "got {lines:#?}"
    );
    assert!(
        warns[0].contains(&format!("kind=\"{kind}\";")),
        "got {lines:#?}"
    );
    for line in &lines {
        assert!(!line.contains("127.0.0.1"), "got {line}");
        assert!(!line.contains("error decoding"), "got {line}");
    }
}

/// No log line says that the turn was complete.
fn assert_no_complete_turn_warn() {
    let lines = LINES.with(|lines| lines.borrow().clone());
    assert!(
        !lines.iter().any(|l| l.contains("complete turn")),
        "got {lines:#?}"
    );
}

/// Control case. It shows that the server makes a transport error.
#[tokio::test]
async fn content_then_cut_is_an_error() {
    assert_cut_error(&run(&[TEXT], End::Cut).await);
}

#[tokio::test]
async fn complete_turn_then_cut_finishes() {
    capture_lines();
    let events = run(&[TEXT, STOP, USAGE], End::Cut).await;
    assert_finish(&events, FinishReason::Stop);
    assert!(
        matches!(
            events.get(events.len() - 2),
            Some(Ok(ModelEvent::Usage { .. }))
        ),
        "got {events:#?}"
    );
    // reqwest reports a cut chunked body as a decode error.
    assert_cut_warn("decode");
}

#[tokio::test]
async fn length_stop_then_cut_finishes() {
    let stop = STOP.replace("\"stop\"", "\"length\"");
    assert_finish(
        &run(&[TEXT, &stop, USAGE], End::Cut).await,
        FinishReason::Length,
    );
}

#[tokio::test]
async fn name_only_tool_call_then_cut_finishes() {
    let events = run(&[NAME_ONLY_TOOL_CALL], End::Cut).await;
    assert_finish(&events, FinishReason::ToolCalls);
    assert!(
        matches!(
            events.get(events.len() - 2),
            Some(Ok(ModelEvent::ToolCallDelta { name: Some(n), .. })) if n == "get_current_time"
        ),
        "got {events:#?}"
    );
}

#[tokio::test]
async fn stop_without_usage_then_cut_is_an_error() {
    capture_lines();
    assert_cut_error(&run(&[TEXT, STOP], End::Cut).await);
    assert_no_complete_turn_warn();
}

#[tokio::test]
async fn error_object_after_a_complete_turn_is_an_error() {
    // HAND-AUTHORED, not captured (SMA-898).
    let error = "data: {\"error\":{\"message\":\"m\",\"type\":\"server_error\"}}\n\n";
    let events = run(&[TEXT, STOP, USAGE, error], End::Cut).await;
    assert!(
        matches!(events.last(), Some(Err(_))),
        "expected a last Err, got {events:#?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::Finish { .. }))),
        "got {events:#?}"
    );
}

#[tokio::test]
async fn error_text_after_a_complete_turn_is_a_cut_error() {
    // A valid chunk with no choice and an `error` value that is not an object.
    // HAND-AUTHORED, not captured (SMA-898).
    let error = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gpt-4o\",\"choices\":[],\"error\":\"overloaded\"}\n\n";
    assert_cut_error(&run(&[TEXT, STOP, USAGE, error], End::Cut).await);
}

#[tokio::test]
async fn null_error_value_then_cut_finishes() {
    // `"error": null` does not contradict a complete turn. HAND-AUTHORED, not
    // captured (SMA-898).
    let usage = USAGE.replace("\"choices\":[]", "\"choices\":[],\"error\":null");
    assert_ne!(usage, USAGE, "control: the chunk has the `error` key");
    assert_finish(
        &run(&[TEXT, STOP, &usage], End::Cut).await,
        FinishReason::Stop,
    );
}

#[tokio::test]
async fn part_of_the_done_line_then_cut_finishes() {
    // No newline follows the part.
    let events = run(&[TEXT, STOP, USAGE, "data: [DO"], End::Cut).await;
    assert_finish(&events, FinishReason::Stop);
}

#[tokio::test]
async fn invalid_utf8_then_clean_end_is_an_error() {
    let mut payload = [TEXT, STOP, USAGE].concat().into_bytes();
    payload.extend_from_slice(&[0xff, 0xfe]);
    let events = collect(serve(payload, End::Clean).await).await;
    assert_cut_error(&events);
}

#[tokio::test]
async fn read_timeout_after_a_complete_turn_finishes() {
    capture_lines();
    let url = serve([TEXT, STOP, USAGE].concat().into_bytes(), End::Stall).await;
    let client = reqwest::Client::builder()
        .read_timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let events = collect_from(model(url, client)).await;
    assert_finish(&events, FinishReason::Stop);
    assert_cut_warn("timeout");
}

#[tokio::test]
async fn no_item_after_a_cancel_in_the_flush_of_a_cut_body() {
    let url = serve(NAME_ONLY_TOOL_CALL.as_bytes().to_vec(), End::Cut).await;
    let cancel = CancellationToken::new();
    let mut s = model(url, reqwest::Client::new())
        .invoke(request(), cancel.clone())
        .await
        .unwrap();

    let mut saw_usage = false;
    let mut saw_name = false;
    while let Some(item) = s.next().await {
        match item.expect("no error expected before the cancel") {
            ModelEvent::Usage { .. } => saw_usage = true,
            ModelEvent::ToolCallDelta { name: Some(_), .. } => {
                // The name must come from the flush, after `Usage`.
                assert!(saw_usage, "the name must be flushed after Usage");
                saw_name = true;
                cancel.cancel();
                break;
            }
            other => panic!("unexpected item before the flushed name: {other:?}"),
        }
    }
    assert!(saw_name, "control: the stream must give the flushed name");

    let after = s.next().await;
    assert!(
        after.is_none(),
        "no item may follow a cancel, got {after:?}"
    );
}
