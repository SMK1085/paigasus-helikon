//! A response body that is cut after the last chunk (SMA-898).
//!
//! A raw TCP server sends a chunked HTTP response. With `End::Cut`, it closes
//! the socket without the final `0\r\n\r\n` chunk, so the client sees a body
//! error. wiremock cannot do this.
//!
//! Each wire body in this file is HAND-AUTHORED, not captured (SMA-898), except
//! `fixtures/zero_arg_tool_call.raw`.

use std::cell::RefCell;
use std::sync::Once;
use std::time::Duration;

use futures_util::StreamExt;
use paigasus_helikon_core::{CancellationToken, FinishReason, Model, ModelError, ModelEvent};
use paigasus_helikon_providers_gemini::GeminiModel;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

mod common;
use common::{accept_request, request};

/// A text chunk. HAND-AUTHORED, not captured (SMA-898).
const TEXT: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"a\"}]}}]}\n\n";

/// A text chunk with `STOP` and usage. HAND-AUTHORED, not captured (SMA-898).
const STOP: &str = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"b\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":1}}\n\n";

/// How the server ends the chunked body.
#[derive(Debug, Clone, Copy)]
enum End {
    /// Close the socket with no final chunk.
    Cut,
    /// Send the final chunk first.
    Clean,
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
        sock.shutdown().await.unwrap();
    });
    format!("http://{addr}")
}

async fn collect(base_url: String) -> Vec<Result<ModelEvent, ModelError>> {
    let model = GeminiModel::developer("gemini-3.8-flash")
        .api_key("k")
        .base_url(base_url)
        .build()
        .unwrap();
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
    let events = run(&[TEXT, STOP], End::Cut).await;
    assert_finish(&events, FinishReason::Stop);
    assert!(
        matches!(
            events.get(events.len() - 2),
            Some(Ok(ModelEvent::Usage { .. }))
        ),
        "got {events:#?}"
    );

    let lines = LINES.with(|lines| lines.borrow().clone());
    let warns: Vec<&String> = lines
        .iter()
        .filter(|l| l.starts_with("level=WARN;"))
        .collect();
    assert_eq!(warns.len(), 1, "got {lines:#?}");
    assert!(
        warns[0].contains("target=paigasus::gemini::sse;"),
        "got {lines:#?}"
    );
    assert!(
        warns[0].contains("message=response body cut after a complete turn;"),
        "got {lines:#?}"
    );
    // reqwest reports a cut chunked body as a decode error.
    assert!(warns[0].contains("kind=\"decode\";"), "got {lines:#?}");
    for line in &lines {
        assert!(!line.contains("127.0.0.1"), "got {line}");
        assert!(!line.contains("error decoding"), "got {line}");
    }
}

#[tokio::test]
async fn crlf_framed_turn_then_cut_finishes() {
    // CAPTURED from the Gemini Developer API (`gemini-3.8-flash`) on
    // 2026-11-24. The file is a byte-for-byte copy of
    // `tests/provider-stream-conformance/fixtures/gemini/zero_arg_tool_call.raw`,
    // so that no test of this crate reads a file outside the crate. It has
    // CRLF line endings. See `zero_arg_script_is_the_capture_byte_for_byte` in
    // the conformance suite for the full provenance.
    let payload = include_bytes!("fixtures/zero_arg_tool_call.raw");
    let events = collect(serve(payload.to_vec(), End::Cut).await).await;
    assert_finish(&events, FinishReason::ToolCalls);
    let names: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Ok(ModelEvent::ToolCallDelta { name, .. }) => name.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["get_current_time"], "got {events:#?}");
}

#[tokio::test]
async fn safety_stop_then_cut_finishes() {
    // HAND-AUTHORED, not captured (SMA-898).
    let stop = "data: {\"candidates\":[{\"finishReason\":\"SAFETY\"}],\"usageMetadata\":{\"promptTokenCount\":1,\"candidatesTokenCount\":1}}\n\n";
    assert_finish(&run(&[stop], End::Cut).await, FinishReason::ContentFilter);
}

#[tokio::test]
async fn stop_without_usage_then_cut_is_an_error() {
    // HAND-AUTHORED, not captured (SMA-898).
    let stop = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"b\"}]},\"finishReason\":\"STOP\"}]}\n\n";
    capture_lines();
    assert_cut_error(&run(&[TEXT, stop], End::Cut).await);
    assert_no_complete_turn_warn();
}

#[tokio::test]
async fn continuation_then_cut_is_an_error() {
    let stop = STOP.replace("\"STOP\"", "\"CONTINUATION\"");
    assert_cut_error(&run(&[TEXT, &stop], End::Cut).await);
}

#[tokio::test]
async fn skipped_chunk_then_cut_is_an_error() {
    // HAND-AUTHORED, not captured (SMA-898).
    assert_cut_error(&run(&[TEXT, STOP, "data: {not json\n\n"], End::Cut).await);
}

#[tokio::test]
async fn skipped_chunk_before_the_stop_then_cut_is_an_error() {
    // HAND-AUTHORED, not captured (SMA-898). The skipped chunk can hold content
    // that the turn lost.
    let events = run(&[TEXT, "data: {not json\n\n", STOP], End::Cut).await;
    assert_cut_error(&events);
}

#[tokio::test]
async fn error_object_after_a_complete_turn_is_an_error() {
    // HAND-AUTHORED, not captured (SMA-898). The 503 event of
    // `gemini_streaming.rs`.
    let error = "data: {\"error\":{\"code\":503,\"message\":\"This model is currently experiencing high demand.\",\"status\":\"UNAVAILABLE\"}}\n\n";
    let events = run(&[TEXT, STOP, error], End::Cut).await;
    assert!(
        matches!(events.last(), Some(Err(ModelError::Unavailable))),
        "got {events:#?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Ok(ModelEvent::Finish { .. }))),
        "got {events:#?}"
    );
}

#[tokio::test]
async fn part_of_an_event_then_cut_finishes() {
    // HAND-AUTHORED, not captured (SMA-898). No newline follows the part.
    let events = run(&[TEXT, STOP, "data: {\"candidates\":[{\"con"], End::Cut).await;
    assert_finish(&events, FinishReason::Stop);
}

#[tokio::test]
async fn invalid_utf8_then_clean_end_is_an_error() {
    // HAND-AUTHORED, not captured (SMA-898).
    let mut payload = [TEXT, STOP].concat().into_bytes();
    payload.extend_from_slice(&[0xff, 0xfe]);
    let events = collect(serve(payload, End::Clean).await).await;
    assert_cut_error(&events);
}
