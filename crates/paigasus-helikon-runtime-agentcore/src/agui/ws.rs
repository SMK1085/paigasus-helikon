//! AG-UI `GET /ws` — bidirectional AG-UI event exchange.
//!
//! Same connection lifecycle as the HTTP-protocol `GET /ws` (`crate::ws`): a
//! `tokio::select!` loop races reading the next inbound frame against draining the
//! in-flight run's events, a fresh [`CancellationToken`] and run context per run (a
//! cancellation token is one-shot, so a per-connection context would leave the *second*
//! message on any connection starting already-cancelled), a 2 MiB inbound cap, and
//! binary frames closed with 1003. See `crate::ws`'s module docs for why each of those
//! is load-bearing.
//!
//! It differs in exactly four ways:
//!
//! 1. Inbound text frames are parsed as a `RunAgentInput` ([`RunRequest`]) rather than
//!    [`crate::InvocationRequest`].
//! 2. Each run gets its own [`EventMapper`], seeded with `thread_id` (the header
//!    session id, else the body's `threadId`, else a fresh UUID) and `run_id` (the
//!    body's `runId`, else a fresh UUID).
//! 3. Each run resolves a **fresh, unshared session** via `InMemorySessionProvider::new(1)`
//!    rather than the server's configured session provider — see `agui::sse`'s module
//!    docs for why: AG-UI clients resend the whole conversation in `messages`, and
//!    [`Runner::run_streamed`] seeds `history ++ input.messages`, so a persisted
//!    session would double-count every prior turn.
//! 4. Outbound frames are AG-UI events (via [`EventMapper::push`]/[`EventMapper::finish`])
//!    rather than raw [`AgentEvent`] JSON, paced through a [`FrameBudget`] that splits
//!    oversize frames on their `delta` field rather than wrapping them in
//!    `helikon.chunk` envelopes.
//!
//! # Every run emits exactly one `RUN_STARTED`
//!
//! Exactly the same contract point `agui::sse` documents, and for the same reason:
//! nothing in `Agent` requires an implementation to emit the core
//! `AgentEvent::RunStarted` convention most (not all) agents follow, but AG-UI's
//! contract opens every run with `RUN_STARTED` regardless. `connection` emits the
//! frame itself, unconditionally, as the first frame of each run — before the agent has
//! produced anything — and [`send_mapped`] discards any `AgentEvent::RunStarted` the
//! agent's own stream produces, so a well-behaved agent's own signal never produces a
//! second, duplicate frame.
//!
//! # A run that ends without a terminal event still closes cleanly
//!
//! [`Runner::run_streamed`] usually guarantees a terminal `RunCompleted`/`RunFailed` —
//! synthesizing one on cancellation or timeout — but an agent whose stream simply ends
//! with neither a terminal event nor a cancellation in flight defeats even that. This
//! is what [`InFlightOutcome::Closed`] exists for: `connection` calls
//! [`EventMapper::finish`] the moment that run's channel closes, whether or not another
//! inbound message ever arrives, so a text or tool-call span left open by such a stream
//! is closed on the wire promptly rather than only at connection teardown (which may be
//! never).
//!
//! A body that is refused sends a `RUN_ERROR` frame (`VALIDATION_ERROR`) and keeps
//! the connection open, exactly like a run whose input is otherwise invalid — a
//! malformed frame is a client error, not a reason to drop the socket.
//!
//! [`Runner::run_streamed`]: paigasus_helikon_core::Runner::run_streamed

use std::sync::Arc;

use axum::{
    extract::{
        ws::{CloseFrame, Message, WebSocket},
        State, WebSocketUpgrade,
    },
    http::request::Parts,
    response::Response,
};
use futures_util::{SinkExt as _, StreamExt as _};
use paigasus_helikon_core::{AgentEvent, CancellationToken, Session};
use paigasus_helikon_runtime_axum::{InMemorySessionProvider, SessionKey, SessionProvider as _};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    agui::{
        map::EventMapper,
        types::{event, Rules, RunRequest},
    },
    delta_ledger::CutSignal,
    error::AgentCoreError,
    frame::{FrameBudget, SplitStrategy},
    server::AppState,
    session::extract_session_id,
};

/// Maximum bytes accepted in one inbound frame, matching `/invocations`' body cap and
/// the HTTP-protocol `/ws`.
const MAX_INBOUND_BYTES: usize = 2 * 1024 * 1024;

/// `GET /ws` — upgrade to a WebSocket carrying `RunAgentInput`/AG-UI-event vocabulary.
/// See the [module docs](self) for the full contract and how it differs from the
/// HTTP-protocol `/ws` (`crate::ws::ws_upgrade`).
pub(crate) async fn ws_upgrade<Ctx: Send + Sync + 'static>(
    State(state): State<AppState<Ctx>>,
    upgrade: WebSocketUpgrade,
    parts: Parts,
) -> Result<Response, AgentCoreError> {
    // Severed from `parts.headers` (owned, not borrowed) before `parts` moves into the
    // upgrade callback below.
    let session_id = extract_session_id(&parts.headers)?.map(str::to_owned);
    Ok(upgrade
        .max_message_size(MAX_INBOUND_BYTES)
        .on_upgrade(move |socket| connection(socket, state, parts, session_id)))
}

/// The in-flight run's cancel token, its detached driver task, the receiving end of the
/// channel that driver forwards events through, and the [`EventMapper`] translating
/// this run's [`AgentEvent`]s into AG-UI frames.
struct InFlight {
    cancel: CancellationToken,
    handle: tokio::task::JoinHandle<()>,
    rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    mapper: EventMapper,
}

/// What racing the in-flight run's event channel produced.
enum InFlightOutcome {
    /// One event arrived; map and send it.
    Event(AgentEvent),
    /// The channel closed — the run's driver task has finished (with or without a
    /// terminal event ever having been observed).
    Closed,
}

/// `select!` helper: await the in-flight run's next event, or never resolve if no run
/// is active — so `select!` simply never picks this branch while `in_flight` is `None`.
async fn recv_in_flight(in_flight: &mut Option<InFlight>) -> InFlightOutcome {
    match in_flight {
        Some(f) => match f.rx.recv().await {
            Some(ev) => InFlightOutcome::Event(ev),
            None => InFlightOutcome::Closed,
        },
        None => std::future::pending().await,
    }
}

/// Cancel an in-flight run, flush what it already produced (through its own
/// [`EventMapper`]), and wait for its detached task to finish — then close any pairs
/// that run's mapper still has open.
///
/// Draining *while* waiting is load-bearing twice over; see `crate::ws::finish_run`'s
/// doc comment for the deadlock this avoids (a chatty driver parked on a full channel)
/// and why the buffered tail must reach the client rather than being dropped. The
/// closing step at the end is this endpoint's own addition: a stream this run's `Agent`
/// produced may have left a text or tool-call span open, and finishing it here — not
/// only at connection teardown — is what lets the client see it promptly rather than
/// only once the whole connection ends (which may be never).
async fn finish_run<S>(sink: &mut S, budget: &mut FrameBudget, run: InFlight)
where
    S: futures_util::Sink<Message> + Unpin,
{
    let InFlight {
        cancel,
        mut handle,
        mut rx,
        mut mapper,
    } = run;
    cancel.cancel();
    loop {
        tokio::select! {
            maybe_ev = rx.recv() => match maybe_ev {
                Some(ev) => send_mapped(sink, budget, &mut mapper, ev).await,
                // The channel closed with the join not yet observed as complete —
                // fall through to reap the (by now certainly-finished) task below.
                None => break,
            },
            // `&mut handle` (not `handle`) so a loop iteration that takes the
            // `rx.recv()` branch instead can poll the same handle again next time
            // rather than having moved it away.
            result = &mut handle => {
                let _ = result;
                // The task is done, so `tx` (owned by its async block) has already
                // been dropped; drain whatever it buffered before returning. Do not
                // await `handle` again afterward — a `JoinHandle` panics if polled
                // past completion.
                while let Some(ev) = rx.recv().await {
                    send_mapped(sink, budget, &mut mapper, ev).await;
                }
                send_finish(sink, budget, &mut mapper).await;
                return;
            }
        }
    }
    let _ = handle.await;
    send_finish(sink, budget, &mut mapper).await;
}

/// Drive one upgraded connection: read `RunAgentInput` requests, run them, stream AG-UI
/// events back. See the [module docs](self) for the full contract.
async fn connection<Ctx: Send + Sync + 'static>(
    socket: WebSocket,
    state: AppState<Ctx>,
    parts: Parts,
    session_id: Option<String>,
) {
    let (mut sink, mut stream) = socket.split();
    let mut budget = FrameBudget::new_with_splitter(SplitStrategy::Content { field: "delta" });
    let mut in_flight: Option<InFlight> = None;

    loop {
        tokio::select! {
            maybe_msg = stream.next() => {
                let Some(Ok(msg)) = maybe_msg else { break; };
                let text = match msg {
                    Message::Text(t) => t,
                    Message::Binary(_) => {
                        if let Some(prev) = in_flight.take() {
                            finish_run(&mut sink, &mut budget, prev).await;
                        }
                        let _ = close_unsupported(&mut sink).await;
                        return;
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) => continue,
                };

                // Interrupt: cancel the previous run (if any), flush its buffered
                // tail through its own mapper, and await its task — its finalize
                // step must land before the next run's context is built.
                if let Some(prev) = in_flight.take() {
                    finish_run(&mut sink, &mut budget, prev).await;
                }

                let request = match RunRequest::parse(text.as_bytes(), Rules::AgentCore, false) {
                    Ok(r) => r,
                    Err(refusal) => {
                        send_frames(
                            &mut sink,
                            &mut budget,
                            vec![event::run_error("VALIDATION_ERROR", &refusal.message)],
                        )
                        .await;
                        continue;
                    }
                };

                let thread_id = session_id
                    .clone()
                    .or(request.thread_id)
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let run_id = request
                    .run_id
                    .unwrap_or_else(|| Uuid::new_v4().to_string());

                // Fresh, unshared session per run — never the server's configured
                // provider. See the module docs for why.
                let session: Arc<dyn Session> = match InMemorySessionProvider::new(1)
                    .session(SessionKey::new(None, None))
                    .await
                {
                    Ok(s) => s,
                    Err(e) => {
                        send_frames(
                            &mut sink,
                            &mut budget,
                            vec![event::server_error(&e)],
                        )
                        .await;
                        continue;
                    }
                };

                // A fresh token and a fresh RunContext per run: CancellationToken is
                // one-shot.
                let cancel = CancellationToken::new();
                let ctx = match state.context.build(&parts, session, cancel.clone()).await {
                    Ok(c) => c,
                    Err(e) => {
                        send_frames(
                            &mut sink,
                            &mut budget,
                            vec![event::server_error(&e)],
                        )
                        .await;
                        continue;
                    }
                };
                let ctx = crate::invoke::restrict_unsupported_run_features(ctx);

                let (tx, rx) = tokio::sync::mpsc::channel::<AgentEvent>(64);
                let runner = Arc::clone(&state.runner);
                let agent = Arc::clone(&state.agent);
                let run_config = state.run_config.clone();
                let agent_input = request.input;
                // Take the signal before the run starts, so that its deadline is not
                // after the deadline of the runner.
                let cut = CutSignal::new(cancel.clone(), run_config.timeout);

                // Detached driver, exactly as `crate::ws`'s does: the runner's
                // finalize step only runs when its stream is driven to termination,
                // so drain unconditionally. `tx.send` blocks once the 64-slot channel
                // fills, so whoever supersedes this run must keep draining `rx` (see
                // `finish_run`) rather than just awaiting `handle` — otherwise nobody
                // ever frees a slot and this task never returns.
                let handle = tokio::spawn(async move {
                    let mut events = match runner
                        .run_streamed(agent.as_ref(), ctx, agent_input, run_config)
                        .await
                    {
                        Ok(streaming) => streaming.events,
                        Err(e) => futures_util::stream::iter(vec![AgentEvent::RunFailed {
                            error: e.to_string(),
                        }])
                        .boxed(),
                    };
                    while let Some(ev) = events.next().await {
                        let _ = tx.send(ev).await;
                    }
                });

                // AG-UI's contract opens every run with `RUN_STARTED`, but nothing in
                // `Agent` requires an implementation to emit the core
                // `AgentEvent::RunStarted` convention most (not all) agents follow —
                // see `agui::sse`'s module docs for the full rationale, which applies
                // identically here. Emit it ourselves, before the agent has produced
                // anything; `send_mapped` discards any `AgentEvent::RunStarted` this
                // run's own stream produces, so a well-behaved agent's own signal never
                // produces a duplicate.
                let mapper = EventMapper::new(
                    thread_id,
                    run_id,
                    request.parent_run_id,
                    request.tool_call_ids,
                )
                .with_cut_signal(cut);
                send_frames(&mut sink, &mut budget, vec![mapper.run_started()]).await;
                in_flight = Some(InFlight { cancel, handle, rx, mapper });
            }
            outcome = recv_in_flight(&mut in_flight) => {
                match outcome {
                    InFlightOutcome::Event(ev) => {
                        if let Some(run) = in_flight.as_mut() {
                            send_mapped(&mut sink, &mut budget, &mut run.mapper, ev).await;
                        }
                    }
                    // The channel closed on its own (not via an interrupt or a binary
                    // frame): the run's stream ended, but nothing guarantees it ended
                    // with a terminal event. Join the (by now finished) task and close
                    // whatever the mapper still has open, immediately rather than only
                    // at connection teardown, then clear `in_flight` so a later
                    // interrupt does not try to finish this run a second time.
                    InFlightOutcome::Closed => {
                        if let Some(run) = in_flight.take() {
                            let InFlight { handle, mut mapper, .. } = run;
                            let _ = handle.await;
                            send_finish(&mut sink, &mut budget, &mut mapper).await;
                        }
                    }
                }
            }
        }
    }

    if let Some(prev) = in_flight {
        finish_run(&mut sink, &mut budget, prev).await;
    }
}

/// Map one event through `mapper` and send every resulting frame.
///
/// Drops the agent's own `AgentEvent::RunStarted`, if it emits one: the transport
/// already sent its own synthetic `RUN_STARTED` before this run's driver was spawned
/// (see `connection`), and the two map to the identical frame — forwarding the
/// agent's copy too would duplicate it on the wire.
async fn send_mapped<S>(
    sink: &mut S,
    budget: &mut FrameBudget,
    mapper: &mut EventMapper,
    ev: AgentEvent,
) where
    S: futures_util::Sink<Message> + Unpin,
{
    if matches!(ev, AgentEvent::RunStarted { .. }) {
        return;
    }
    send_frames(sink, budget, mapper.push(&ev)).await;
}

/// Close whatever `mapper` still has open and send the resulting frames, if any.
async fn send_finish<S>(sink: &mut S, budget: &mut FrameBudget, mapper: &mut EventMapper)
where
    S: futures_util::Sink<Message> + Unpin,
{
    send_frames(sink, budget, mapper.finish()).await;
}

/// Serialize and write a batch of AG-UI frames, in order, each through the frame budget.
async fn send_frames<S>(sink: &mut S, budget: &mut FrameBudget, frames: Vec<Value>)
where
    S: futures_util::Sink<Message> + Unpin,
{
    for frame in frames {
        // Pace immediately before each write, never once for the whole batch — see
        // `FrameBudget::frames`.
        for wire_frame in budget.frames(frame) {
            budget.tick().await;
            if sink.send(Message::text(wire_frame)).await.is_err() {
                return;
            }
        }
    }
}

/// Close with 1003 Unsupported Data — this endpoint has no binary input model in v0.
async fn close_unsupported<S>(sink: &mut S) -> Result<(), S::Error>
where
    S: futures_util::Sink<Message> + Unpin,
{
    sink.send(Message::Close(Some(CloseFrame {
        code: 1003,
        reason: "binary frames are not supported".into(),
    })))
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use futures_util::{
        stream::{self, BoxStream, StreamExt as _},
        SinkExt as _,
    };
    use paigasus_helikon_core::{
        Agent, AgentError, AgentEvent, AgentInput, RunConfig, RunContext, TokenUsage,
    };
    use tokio_tungstenite::tungstenite::Message;

    use crate::{agui::sse::tests::CutAgent, AgentCoreServer};

    struct TinyAgent;

    #[async_trait]
    impl Agent<()> for TinyAgent {
        fn name(&self) -> &str {
            "tiny"
        }
        fn description(&self) -> &str {
            "emits one token then completes"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            Ok(stream::iter(vec![
                AgentEvent::TokenDelta {
                    text: "hi".to_owned(),
                },
                AgentEvent::RunCompleted {
                    usage: TokenUsage::default(),
                },
            ])
            .boxed())
        }
    }

    async fn spawn() -> String {
        let server = AgentCoreServer::builder()
            .agent(Arc::new(TinyAgent))
            .with_default_context()
            .build()
            .unwrap();
        let router = server.agui_router();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("ws://{addr}/ws")
    }

    async fn read_until_finished<S>(sock: &mut S) -> Vec<String>
    where
        S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>>
            + Unpin,
    {
        let mut kinds = Vec::new();
        while let Some(Ok(msg)) = sock.next().await {
            if let Message::Text(t) = msg {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                let ty = v["type"].as_str().unwrap().to_owned();
                let done = ty == "RUN_FINISHED" || ty == "RUN_ERROR";
                kinds.push(ty);
                if done {
                    break;
                }
            }
        }
        kinds
    }

    #[tokio::test]
    async fn ws_streams_agui_events() {
        let url = spawn().await;
        let (mut sock, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        sock.send(Message::text(
            r#"{"threadId":"t1","runId":"r1","messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();
        let kinds = read_until_finished(&mut sock).await;
        assert!(
            kinds.contains(&"TEXT_MESSAGE_START".to_owned()),
            "{kinds:?}"
        );
        assert!(kinds.contains(&"TEXT_MESSAGE_END".to_owned()), "{kinds:?}");
        assert_eq!(kinds.last().unwrap(), "RUN_FINISHED");
    }

    #[tokio::test]
    async fn two_sequential_requests_on_one_connection_both_complete() {
        let url = spawn().await;
        let (mut sock, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        for run in ["r1", "r2"] {
            let body = format!(
                r#"{{"threadId":"t1","runId":"{run}","messages":[{{"role":"user","content":"x"}}]}}"#
            );
            sock.send(Message::text(body)).await.unwrap();
            let kinds = read_until_finished(&mut sock).await;
            assert_eq!(
                kinds.last().unwrap(),
                "RUN_FINISHED",
                "run {run}: {kinds:?}"
            );
        }
    }

    #[tokio::test]
    async fn binary_frames_are_rejected_with_close_code_1003() {
        let url = spawn().await;
        let (mut sock, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        sock.send(Message::binary(vec![1, 2, 3])).await.unwrap();
        let mut code = None;
        while let Some(Ok(msg)) = sock.next().await {
            if let Message::Close(Some(f)) = msg {
                code = Some(u16::from(f.code));
                break;
            }
        }
        assert_eq!(code, Some(1003));
    }

    // ── Regressions found in review round 1 ────────────────────────────────────

    /// Regression: AG-UI's contract opens every run with `RUN_STARTED`
    /// (`agui::sse`'s module docs), but nothing in `Agent` requires an
    /// implementation to emit the core `AgentEvent::RunStarted` convention.
    /// `TinyAgent` (like the AG-UI contract itself) does not, so the very first
    /// frame on the wire must still be a synthesized `RUN_STARTED` — not
    /// `TEXT_MESSAGE_START`, which a conformant client verifying the first event
    /// would reject.
    #[tokio::test]
    async fn first_frame_is_run_started() {
        let url = spawn().await;
        let (mut sock, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        sock.send(Message::text(
            r#"{"threadId":"t1","runId":"r1","messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();
        let Some(Ok(Message::Text(t))) = sock.next().await else {
            panic!("expected a text frame first");
        };
        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(
            v["type"], "RUN_STARTED",
            "the first frame on the wire must be RUN_STARTED: {v:?}"
        );
        assert_eq!(v["threadId"], "t1");
        assert_eq!(v["runId"], "r1");
    }

    /// Echoes its own `RunStarted`, like a real `LlmAgent` that follows the core
    /// convention this transport must not require.
    struct SelfAnnouncingAgent;

    #[async_trait]
    impl Agent<()> for SelfAnnouncingAgent {
        fn name(&self) -> &str {
            "self-announcing"
        }
        fn description(&self) -> &str {
            "emits its own RunStarted, like a real LlmAgent"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            Ok(stream::iter(vec![
                AgentEvent::RunStarted {
                    agent: "self-announcing".to_owned(),
                },
                AgentEvent::RunCompleted {
                    usage: TokenUsage::default(),
                },
            ])
            .boxed())
        }
    }

    /// Regression: the transport's own synthetic `RUN_STARTED` and a well-behaved
    /// agent's own `AgentEvent::RunStarted` both map to the identical frame — only
    /// one may reach the wire.
    #[tokio::test]
    async fn an_agents_own_run_started_event_does_not_duplicate_the_frame() {
        let server = AgentCoreServer::<()>::builder()
            .agent(Arc::new(SelfAnnouncingAgent))
            .with_default_context()
            .build()
            .unwrap();
        let router = server.agui_router();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let url = format!("ws://{addr}/ws");
        let (mut sock, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        sock.send(Message::text(
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();
        let kinds = read_until_finished(&mut sock).await;
        let count = kinds.iter().filter(|k| *k == "RUN_STARTED").count();
        assert_eq!(
            count, 1,
            "exactly one RUN_STARTED frame, got {count} in {kinds:?}"
        );
    }

    /// Opens a text span and ends its stream with no terminal event at all — no
    /// real `RunCompleted`/`RunFailed`, and no cancellation/timeout for
    /// `TokioRunner` to synthesize one from.
    struct TrailsOffAgent;

    #[async_trait]
    impl Agent<()> for TrailsOffAgent {
        fn name(&self) -> &str {
            "trails-off"
        }
        fn description(&self) -> &str {
            "streams one token then ends its stream with no terminal event"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            Ok(stream::iter(vec![AgentEvent::TokenDelta {
                text: "partial".to_owned(),
            }])
            .boxed())
        }
    }

    /// Regression (review round 1, Important 2, mutation-checked): this is the
    /// property `InFlightOutcome::Closed` exists for. A run whose channel closes
    /// with no terminal event must still have its dangling `TEXT_MESSAGE` span
    /// closed — promptly, with no further frame sent by the client, and without
    /// the connection itself closing. Deleting the `Closed` arm (reverting to
    /// `crate::ws`'s bare `Option<AgentEvent>` shape) leaves this dangling forever,
    /// since nothing else in this run's lifecycle ever calls `EventMapper::finish`
    /// again absent a second inbound message. Wrapped in a timeout because that
    /// regression manifests as a hang, not a failure.
    #[tokio::test]
    async fn a_run_that_ends_without_a_terminal_event_closes_its_span_without_a_further_frame_or_closing(
    ) {
        let server = AgentCoreServer::<()>::builder()
            .agent(Arc::new(TrailsOffAgent))
            .with_default_context()
            .build()
            .unwrap();
        let router = server.agui_router();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let url = format!("ws://{addr}/ws");
        let (mut sock, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        sock.send(Message::text(
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();

        let kinds = tokio::time::timeout(Duration::from_secs(5), async {
            let mut kinds = Vec::new();
            for _ in 0..5 {
                let Some(Ok(Message::Text(t))) = sock.next().await else {
                    break;
                };
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                kinds.push(v["type"].as_str().unwrap().to_owned());
            }
            kinds
        })
        .await
        .expect(
            "the dangling span must close once the run's channel ends, not hang \
             waiting for a terminal event that will never arrive",
        );
        assert_eq!(
            kinds,
            vec![
                "RUN_STARTED",
                "TEXT_MESSAGE_START",
                "TEXT_MESSAGE_CONTENT",
                "TEXT_MESSAGE_END",
                "RUN_ERROR",
            ],
            "the span must close and the run must end: {kinds:?}"
        );

        // No further frame was sent by the client, and the connection must not
        // have closed on its own: nothing should arrive within a short window.
        let further = tokio::time::timeout(Duration::from_millis(300), sock.next()).await;
        assert!(
            further.is_err(),
            "expected no further frame (in particular no Close) once the span \
             closed, got {further:?}"
        );
    }

    /// Regression: a body that fails to parse must surface as a `RUN_ERROR` frame
    /// (never a raw disconnect) and must leave the connection open for a
    /// subsequent, valid request.
    #[tokio::test]
    async fn a_malformed_body_yields_a_validation_error_frame_and_keeps_the_connection_open() {
        let url = spawn().await;
        let (mut sock, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
        sock.send(Message::text("not json at all")).await.unwrap();

        let mut code = None;
        while let Some(Ok(msg)) = sock.next().await {
            if let Message::Text(t) = msg {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                if v["type"] == "RUN_ERROR" {
                    code = v["code"].as_str().map(str::to_owned);
                    break;
                }
            }
        }
        assert_eq!(
            code.as_deref(),
            Some("VALIDATION_ERROR"),
            "a malformed body must yield a VALIDATION_ERROR RUN_ERROR frame"
        );

        // The connection must still be open: a subsequent valid request completes.
        sock.send(Message::text(
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();
        let kinds = read_until_finished(&mut sock).await;
        assert_eq!(
            kinds.last().unwrap(),
            "RUN_FINISHED",
            "the connection must stay open after a validation error: {kinds:?}"
        );
    }

    /// Records how many messages each run was given, so a test can prove turn 2
    /// was not handed the conversation twice.
    struct CountingAgent {
        seen: Arc<Mutex<Vec<usize>>>,
    }

    #[async_trait]
    impl Agent<()> for CountingAgent {
        fn name(&self) -> &str {
            "counting"
        }
        fn description(&self) -> &str {
            "records input message counts"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            self.seen.lock().unwrap().push(input.messages.len());
            Ok(stream::iter(vec![AgentEvent::RunCompleted {
                usage: TokenUsage::default(),
            }])
            .boxed())
        }
    }

    /// Regression for the double-counting bug `agui::sse` also guards against:
    /// AG-UI clients resend the full conversation each turn, so a second request
    /// on the *same connection* carrying 3 messages must reach the agent as
    /// exactly 3 — not 3 plus a replayed session history from turn 1's run.
    #[tokio::test]
    async fn turn_two_on_one_connection_does_not_double_count_history() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server = AgentCoreServer::<()>::builder()
            .agent(Arc::new(CountingAgent {
                seen: Arc::clone(&seen),
            }))
            .with_default_context()
            .build()
            .unwrap();
        let router = server.agui_router();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let url = format!("ws://{addr}/ws");
        let (mut sock, _) = tokio_tungstenite::connect_async(&url).await.unwrap();

        sock.send(Message::text(
            r#"{"threadId":"t1","runId":"r1","messages":[{"role":"user","content":"one"}]}"#,
        ))
        .await
        .unwrap();
        let _ = read_until_finished(&mut sock).await;

        sock.send(Message::text(
            r#"{"threadId":"t1","runId":"r2","messages":[
                {"role":"user","content":"one"},
                {"role":"assistant","content":"ok"},
                {"role":"user","content":"two"}
            ]}"#,
        ))
        .await
        .unwrap();
        let _ = read_until_finished(&mut sock).await;

        let counts = seen.lock().unwrap().clone();
        assert_eq!(
            counts,
            vec![1, 3],
            "turn 2 must see exactly the client's 3 messages, not a doubled history: {counts:?}"
        );
    }

    /// Connect to a server with a [`CutAgent`] that streams `deltas`.
    async fn connect_cut(
        deltas: &'static [&'static str],
        config: RunConfig,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let server = AgentCoreServer::<()>::builder()
            .agent(Arc::new(CutAgent(deltas)))
            .with_default_context()
            .run_config(config)
            .build()
            .unwrap();
        let router = server.agui_router();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let url = format!("ws://{addr}/ws");
        tokio_tungstenite::connect_async(&url).await.unwrap().0
    }

    /// The deltas are longer than the message, so only the run timeout tells the mapper
    /// that text is missing.
    #[tokio::test]
    async fn a_timeout_completes_the_message() {
        let config = RunConfig::default().with_timeout(Duration::from_millis(200));
        let mut sock = connect_cut(&["Hello", "Wor"], config).await;
        sock.send(Message::text(
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
        ))
        .await
        .unwrap();

        let text = tokio::time::timeout(Duration::from_secs(5), async {
            let mut text = String::new();
            while let Some(Ok(Message::Text(t))) = sock.next().await {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                if v["type"] == "TEXT_MESSAGE_CONTENT" {
                    text.push_str(v["delta"].as_str().unwrap());
                } else if v["type"] == "RUN_ERROR" {
                    break;
                }
            }
            text
        })
        .await
        .expect("the timeout must end the run");
        assert_eq!(text, "HelloWorld");
    }

    /// The text of the first run after a second request interrupts it.
    async fn interrupted_text(deltas: &'static [&'static str]) -> String {
        let mut sock = connect_cut(deltas, RunConfig::default()).await;
        let body = r#"{"messages":[{"role":"user","content":"hi"}]}"#;
        sock.send(Message::text(body)).await.unwrap();

        // The text of the frames up to the next RUN_STARTED after the delta.
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut text = String::new();
            let mut interrupted = false;
            while let Some(Ok(Message::Text(t))) = sock.next().await {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                if v["type"] == "TEXT_MESSAGE_CONTENT" {
                    text.push_str(v["delta"].as_str().unwrap());
                    if !interrupted {
                        sock.send(Message::text(body)).await.unwrap();
                        interrupted = true;
                    }
                } else if v["type"] == "RUN_STARTED" && interrupted {
                    break;
                }
            }
            text
        })
        .await
        .expect("the second request must end the first run")
    }

    #[tokio::test]
    async fn an_interrupt_completes_the_message_of_the_old_run() {
        let text = interrupted_text(&["Wor"]).await;
        assert_eq!(text, "World");
    }

    /// The first delta is as long as the message, so only the token of the old run tells
    /// the mapper that text is missing.
    #[tokio::test]
    async fn an_interrupt_completes_a_message_after_long_deltas() {
        let text = interrupted_text(&["Hello", "Wor"]).await;
        assert_eq!(text, "HelloWorld");
    }
}
