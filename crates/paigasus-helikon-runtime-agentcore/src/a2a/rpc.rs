//! `POST /` — A2A's JSON-RPC 2.0 method dispatch.
//!
//! # Errors ride an HTTP 200
//!
//! Per the A2A specification a JSON-RPC error is a *body*, not a status code: every
//! well-formed request answers `200` with either a `result` or an `error`. AWS's
//! platform returns real status codes in front of this container; that is platform
//! behaviour and deliberately not mirrored here.
//!
//! The codes emitted are **A2A-specification** codes (see
//! [`rpc_error`](crate::a2a::types) in this crate's `a2a::types` module). AWS's
//! `-32051`…`-32055` table describes conditions the *platform* reports and is never
//! emitted from inside the container.
//!
//! # A disconnect does not cancel a task
//!
//! Unlike `POST /invocations`, no [`CancellationToken`] drop-guard is bound to any
//! response here. `tasks/resubscribe` exists so a client can reattach to a task after a
//! dropped stream — binding a drop-guard would cancel the task on exactly the disconnect
//! resubscription is meant to survive, so a resubscribing client could only ever find a
//! cancelled task. The detached driver runs to its terminal regardless of who is
//! listening; only `tasks/cancel` produces `canceled`.
//!
//! # The artifacts
//!
//! Each branch of a parallel or graph agent has its own artifact, so the texts of two
//! branches that run at the same time never mix. [`artifact_id`] makes the id from the
//! branch path. The path holds branch keys and node names, so a client can see them. The
//! run itself has the artifact `agent_response`. The id is the same for each invocation of
//! a branch. Two parallel agents of a sequence can also have an equal key. Their branches
//! then share one artifact, which has the texts one after the other.
//!
//! Each text delta goes out as one `artifact-update` frame. A finished message can
//! hold text that no delta carried: after a cancel or a timeout, the workflow agents
//! yield no deltas, and a custom agent can yield none at all. The driver sends only
//! that missing text.
//!
//! The answer of a parallel or graph agent repeats texts of its branches. It goes out in
//! full, because `agent_response` must hold the final answer of the run. After a cut
//! there is no answer. A custom agent can hide the markers of the branches. Then all text
//! has one artifact, and a JSON object of finished texts goes out only when the run
//! streamed no text.
//!
//! The `branch_ledger` module gives the limits of this match.
//!
//! The first frame of an artifact in a run has `append: false`, and the others have
//! `append: true`. The official Python SDK ignores or refuses `append: true` for an
//! artifact that it does not know. If the store refuses a frame, the next frame of the
//! artifact has `append: false` and the full text until then. If no other text follows,
//! that frame goes out at the end of the run. `lastChunk` is always `false`, because a
//! later message can continue each artifact.
//!
//! The stored task holds what a client builds from the frames, with `agent_response`
//! first. In a second run of a task, a new artifact replaces the one with the same id,
//! and the others stay. So after a cut of the second run, `agent_response` can hold the
//! answer of the first run. A second run with text also removes each stored artifact whose
//! id is not `agent_response` or below it, for example a random id of an earlier release.
//! If the store cannot read the task at the end of a run with text, the artifacts of the
//! earlier runs are lost.
//!
//! Limits of the live frames:
//!
//! - The in-memory store keeps the last 512 events of a task. So a slow reader, or a
//!   `tasks/resubscribe` that starts at the first event, can miss the `append: false`
//!   frame of an artifact. The client must then read the task with `tasks/get`.
//! - A run that panics stores no artifacts, but its frames went out before.
//! - Two live runs on one task replace the artifacts of each other. A frame of one run can
//!   also add its text to the artifact of the other run.
//!
//! # The end of a live stream
//!
//! A [`TaskStore`](crate::TaskStore) ends a subscription when the task is terminal and
//! has no new event. The driver writes the last events after that: `tasks/cancel` sets
//! `canceled` at once, and a finished run sets its state before its final status frame.
//! So when a subscription ends and its last event is not a final frame with a terminal
//! state, the stream waits for the driver to end, and then subscribes again. It waits
//! at most 10 seconds, and it does this one time. This applies only to a driver that
//! runs in this container. The stream cannot wait for a driver in a different container.
//!
//! # A run that panics
//!
//! The driver task catches the panic. It gives a task that is not terminal the state
//! `failed`, and writes the final status frame. A terminal state that the store already
//! holds stays, for example `canceled` or `completed`, and so does a stored artifact.
//! A run that panics before it stores its artifact gives the task none.
//!
//! When a newer run of the same task is live in this container, the older run changes
//! nothing and writes no frame. The newer run ends the task.

use std::{panic::AssertUnwindSafe, sync::Arc, time::Duration};

use axum::{
    extract::{Request, State},
    response::{
        sse::{Event, KeepAlive},
        IntoResponse as _, Response, Sse,
    },
    Json,
};
use futures_util::{
    stream::{self, BoxStream},
    FutureExt as _, StreamExt as _,
};
use paigasus_helikon_core::{
    AgentEvent, AgentInput, BranchTracker, CancellationToken, ContentPart, Item,
};
use paigasus_helikon_runtime_axum::SessionKey;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::{
    a2a::types::{
        now_rfc3339, rpc_error, Artifact, JsonRpcRequest, JsonRpcResponse, MessageSendParams, Part,
        Task, TaskIdParams, TaskKind, TaskState, TaskStatus,
    },
    branch_ledger::{BranchLedger, Finished},
    server::AppState,
    session::extract_session_id,
};

/// Upper bound on the buffered request body (2 MiB), matching `/invocations`.
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

/// The longest time that a stream waits for the driver to write its last events. A
/// driver that hangs must not hold the connection open.
const DRIVER_END_WAIT: Duration = Duration::from_secs(10);

/// The id and the name of the artifact of the run itself.
const RUN_ARTIFACT: &str = "agent_response";

// ── Method names ──────────────────────────────────────────────────────────────
//
// Spelled out as constants rather than inline literals because the dispatch
// fallthrough is a silent `-32601`: a typo would present as "that method does not
// exist" rather than as a failure, and no test would notice.

/// Send a message and receive the completed task.
const M_MESSAGE_SEND: &str = "message/send";
/// Send a message and receive an SSE stream of task updates.
const M_MESSAGE_STREAM: &str = "message/stream";
/// Fetch a task by id.
const M_TASKS_GET: &str = "tasks/get";
/// Cancel an in-flight task.
const M_TASKS_CANCEL: &str = "tasks/cancel";
/// Reattach to a task's event stream.
const M_TASKS_RESUBSCRIBE: &str = "tasks/resubscribe";
/// Prefix covering the whole push-notification-config family
/// (`.../set`, `.../get`, `.../list`, `.../delete`).
const M_PUSH_CONFIG_PREFIX: &str = "tasks/pushNotificationConfig/";

/// Both spellings of the authenticated-extended-card method.
///
/// Published A2A sources disagree between `agent/authenticatedExtendedCard` and
/// `agent/getAuthenticatedExtendedCard` across specification revisions. Since an
/// unmatched name falls through to a silent `-32601` — indistinguishable from "this
/// agent does not implement it" — both are matched deliberately so the answer is the
/// intended `-32004` either way, whichever spelling a client uses.
const M_EXTENDED_CARD: [&str; 2] = [
    "agent/authenticatedExtendedCard",
    "agent/getAuthenticatedExtendedCard",
];

// ── Dispatch ──────────────────────────────────────────────────────────────────

/// `POST /` — dispatch one JSON-RPC 2.0 request. See the [module docs](self).
pub(crate) async fn dispatch<Ctx: Send + Sync + 'static>(
    State(state): State<AppState<Ctx>>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();

    // Validated for its own sake: a malformed session header is a contract violation
    // regardless of which method follows.
    let session_id = match extract_session_id(&parts.headers) {
        Ok(id) => id.map(str::to_owned),
        Err(e) => {
            return rpc_err(Value::Null, rpc_error::INVALID_REQUEST, e.to_string());
        }
    };

    let bytes = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(e) => {
            return rpc_err(
                Value::Null,
                rpc_error::PARSE_ERROR,
                format!("failed to read request body: {e}"),
            );
        }
    };

    let req: JsonRpcRequest = match serde_json::from_slice(&bytes) {
        Ok(r) => r,
        Err(e) => {
            return rpc_err(
                Value::Null,
                rpc_error::PARSE_ERROR,
                format!("parse error: {e}"),
            );
        }
    };
    let id = req.id.clone().unwrap_or(Value::Null);

    if req.jsonrpc != "2.0" {
        return rpc_err(
            id,
            rpc_error::INVALID_REQUEST,
            format!(
                "unsupported jsonrpc version {:?}; expected \"2.0\"",
                req.jsonrpc
            ),
        );
    }

    match req.method.as_str() {
        M_MESSAGE_SEND => send(&state, &parts, session_id, id, req.params).await,
        M_TASKS_GET => tasks_get(&state, id, req.params).await,
        M_MESSAGE_STREAM => stream_message(&state, &parts, session_id, id, req.params).await,
        M_TASKS_RESUBSCRIBE => resubscribe(&state, id, req.params).await,
        M_TASKS_CANCEL => tasks_cancel(&state, id, req.params).await,
        m if m.starts_with(M_PUSH_CONFIG_PREFIX) => rpc_err(
            id,
            rpc_error::PUSH_NOTIFICATION_NOT_SUPPORTED,
            "this agent does not support push notifications",
        ),
        m if M_EXTENDED_CARD.contains(&m) => rpc_err(
            id,
            rpc_error::UNSUPPORTED_OPERATION,
            "this agent does not publish an authenticated extended card",
        ),
        other => rpc_err(
            id,
            rpc_error::METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        ),
    }
}

// ── message/send ──────────────────────────────────────────────────────────────

/// `message/send` — run the agent to completion and return the finished task.
async fn send<Ctx: Send + Sync + 'static>(
    state: &AppState<Ctx>,
    parts: &axum::http::request::Parts,
    session_id: Option<String>,
    id: Value,
    params: Option<Value>,
) -> Response {
    let params = match parse_params::<MessageSendParams>(params) {
        Ok(p) => p,
        Err(msg) => return rpc_err(id, rpc_error::INVALID_PARAMS, msg),
    };

    if params.message.has_non_text_parts() {
        return rpc_err(
            id,
            rpc_error::CONTENT_TYPE_NOT_SUPPORTED,
            "only text parts are supported; file and data parts are not accepted",
        );
    }

    // The platform-issued session header is authoritative over a client-proposed
    // contextId — the same precedence AG-UI mode applies to `threadId`.
    let context_id = session_id
        .clone()
        .or_else(|| params.message.context_id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let task_id = match resolve_task(state, &params.message.task_id, &context_id).await {
        Ok(t) => t,
        Err(resp) => return resp.into_rpc(id),
    };

    let text = params.message.text();
    let handle = match start_run(state, parts, session_id, &task_id, &context_id, text).await {
        Ok(h) => h,
        Err(msg) => return rpc_err(id, rpc_error::INTERNAL_ERROR, msg),
    };

    // Buffered mode: wait for the detached driver to reach the task's terminal.
    if handle.await.is_err() {
        tracing::error!(
            target: "paigasus::runtime_agentcore::a2a",
            task_id = %task_id,
            "a2a run task panicked"
        );
    }

    match state.tasks.get(&task_id).await {
        Ok(Some(task)) => rpc_ok(id, task),
        Ok(None) => rpc_err(
            id,
            rpc_error::INTERNAL_ERROR,
            "the task disappeared while it was running",
        ),
        Err(e) => rpc_err(id, rpc_error::INTERNAL_ERROR, e.to_string()),
    }
}

/// `message/stream` — start a run and stream its task updates as SSE.
///
/// Identical to [`send`] up to the point the driver is spawned; instead of awaiting it,
/// the task's event log is streamed. **No drop-guard is attached** — see the
/// [module docs](self).
async fn stream_message<Ctx: Send + Sync + 'static>(
    state: &AppState<Ctx>,
    parts: &axum::http::request::Parts,
    session_id: Option<String>,
    id: Value,
    params: Option<Value>,
) -> Response {
    let params = match parse_params::<MessageSendParams>(params) {
        Ok(p) => p,
        Err(msg) => return rpc_err(id, rpc_error::INVALID_PARAMS, msg),
    };

    if params.message.has_non_text_parts() {
        return rpc_err(
            id,
            rpc_error::CONTENT_TYPE_NOT_SUPPORTED,
            "only text parts are supported; file and data parts are not accepted",
        );
    }

    let context_id = session_id
        .clone()
        .or_else(|| params.message.context_id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    let task_id = match resolve_task(state, &params.message.task_id, &context_id).await {
        Ok(t) => t,
        Err(failure) => return failure.into_rpc(id),
    };

    let text = params.message.text();
    // The handle is deliberately dropped: the driver is detached and owns the run's
    // lifetime. Nothing here waits for it, and nothing cancels it.
    if let Err(msg) = start_run(state, parts, session_id, &task_id, &context_id, text).await {
        return rpc_err(id, rpc_error::INTERNAL_ERROR, msg);
    }

    // `from = 0` replays the whole log, so subscribing after the driver started cannot
    // miss an event it already appended.
    sse_for_task(state, id, &task_id).await
}

/// `tasks/resubscribe` — reattach to a task's event stream without starting a run.
async fn resubscribe<Ctx: Send + Sync + 'static>(
    state: &AppState<Ctx>,
    id: Value,
    params: Option<Value>,
) -> Response {
    let params = match parse_params::<TaskIdParams>(params) {
        Ok(p) => p,
        Err(msg) => return rpc_err(id, rpc_error::INVALID_PARAMS, msg),
    };
    sse_for_task(state, id, &params.id).await
}

/// Stream a task's event log as SSE, or answer `-32001` when the task is unknown.
///
/// A2A 0.3 (section 3.3.1) requires that each SSE `data` field is a complete JSON-RPC
/// response. The stored log holds the bare events, so each frame is wrapped here, with
/// the id of *this* request: a resubscribe gets its own id.
///
/// The stream also has the events that the driver writes after the task is terminal,
/// if the driver runs in this container. See the [module docs](self).
async fn sse_for_task<Ctx: Send + Sync + 'static>(
    state: &AppState<Ctx>,
    id: Value,
    task_id: &str,
) -> Response {
    // Take the signal before the subscription. A driver that ends between the two
    // calls has no entry, and the subscription can be too old to hold its last events.
    let ended = state.cancels.ended(task_id);
    match state.tasks.subscribe(task_id, 0).await {
        Ok(events) => {
            let events = Tail {
                tasks: Arc::clone(&state.tasks),
                task_id: task_id.to_owned(),
                events,
                next_seq: 0,
                last_is_final: false,
                ended,
            }
            .into_stream();
            Sse::new(events.map(move |ev| {
                Event::default().json_data(JsonRpcResponse::result(id.clone(), ev.payload))
            }))
            .keep_alive(KeepAlive::default())
            .into_response()
        }
        Err(crate::AgentCoreError::NotFound(_)) => rpc_err(
            id,
            rpc_error::TASK_NOT_FOUND,
            format!("task not found: {task_id}"),
        ),
        Err(e) => rpc_err(id, rpc_error::INTERNAL_ERROR, e.to_string()),
    }
}

/// The state of one live stream over a task log.
struct Tail {
    tasks: Arc<dyn crate::TaskStore>,
    task_id: String,
    /// The current subscription.
    events: BoxStream<'static, crate::TaskEvent>,
    /// The sequence number for a second subscription.
    next_seq: u64,
    /// `true` when the last event is a final frame with a terminal state. A log can
    /// hold the final frame of an earlier run, so only the last event counts. The
    /// final frame of an earlier run can also come last, but its state is then open.
    last_is_final: bool,
    /// The signal of the live driver. The stream takes it for the second subscription.
    ended: Option<CancellationToken>,
}

impl Tail {
    /// The events of the task, up to the last event of its driver.
    fn into_stream(self) -> BoxStream<'static, crate::TaskEvent> {
        stream::unfold(self, |mut tail| async move {
            loop {
                if let Some(event) = tail.events.next().await {
                    tail.next_seq = event.seq + 1;
                    tail.last_is_final = ends_task(&event.payload);
                    return Some((event, tail));
                }
                if tail.last_is_final {
                    return None;
                }
                let ended = tail.ended.take()?;
                if tokio::time::timeout(DRIVER_END_WAIT, ended.cancelled())
                    .await
                    .is_err()
                {
                    tracing::debug!(
                        target: "paigasus::runtime_agentcore::a2a",
                        task_id = %tail.task_id,
                        "the driver did not end in time"
                    );
                }
                tail.events = match tail.tasks.subscribe(&tail.task_id, tail.next_seq).await {
                    Ok(events) => events,
                    Err(e) => {
                        tracing::debug!(
                            target: "paigasus::runtime_agentcore::a2a",
                            task_id = %tail.task_id,
                            error = %e,
                            "could not read the last task events"
                        );
                        return None;
                    }
                };
            }
        })
        .boxed()
    }
}

/// `true` for a final status frame with a terminal state.
fn ends_task(payload: &Value) -> bool {
    payload["final"] == true
        && <TaskState as serde::Deserialize>::deserialize(&payload["status"]["state"])
            .is_ok_and(TaskState::is_terminal)
}

/// `tasks/get` — look up a task by id.
async fn tasks_get<Ctx: Send + Sync + 'static>(
    state: &AppState<Ctx>,
    id: Value,
    params: Option<Value>,
) -> Response {
    let params = match parse_params::<TaskIdParams>(params) {
        Ok(p) => p,
        Err(msg) => return rpc_err(id, rpc_error::INVALID_PARAMS, msg),
    };
    match state.tasks.get(&params.id).await {
        Ok(Some(task)) => rpc_ok(id, task),
        Ok(None) => rpc_err(
            id,
            rpc_error::TASK_NOT_FOUND,
            format!("task not found: {}", params.id),
        ),
        Err(e) => rpc_err(id, rpc_error::INTERNAL_ERROR, e.to_string()),
    }
}

/// `tasks/cancel` — cancel an in-flight task.
///
/// The taxonomy, in order:
///
/// | Condition | Answer |
/// | --- | --- |
/// | unknown task | `-32001` TaskNotFound |
/// | already terminal | `-32002` TaskNotCancelable |
/// | no live token in this container | `-32002`, naming the reason |
/// | the `working` → `canceled` swap is refused | `-32002`, stored state untouched |
/// | otherwise | the task, now `canceled` |
///
/// The last row is the race this method exists to get right: the run's driver may write
/// its terminal state between the terminal check above and the swap below. `update_state`
/// is a compare-and-swap precisely so the loser finds out, and a refused swap here means
/// the run finished first — so the answer is "not cancelable" and the stored state is
/// left exactly as the driver wrote it, never overwritten with `canceled`.
async fn tasks_cancel<Ctx: Send + Sync + 'static>(
    state: &AppState<Ctx>,
    id: Value,
    params: Option<Value>,
) -> Response {
    let params = match parse_params::<TaskIdParams>(params) {
        Ok(p) => p,
        Err(msg) => return rpc_err(id, rpc_error::INVALID_PARAMS, msg),
    };
    let task_id = params.id;

    let task = match state.tasks.get(&task_id).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return rpc_err(
                id,
                rpc_error::TASK_NOT_FOUND,
                format!("task not found: {task_id}"),
            );
        }
        Err(e) => return rpc_err(id, rpc_error::INTERNAL_ERROR, e.to_string()),
    };

    if task.status.state.is_terminal() {
        return rpc_err(
            id,
            rpc_error::TASK_NOT_CANCELABLE,
            format!(
                "task {task_id} is already in terminal state {:?}",
                task.status.state
            ),
        );
    }

    if !state.cancels.cancel(&task_id) {
        return rpc_err(
            id,
            rpc_error::TASK_NOT_CANCELABLE,
            format!(
                "task {task_id} has no live run in this container; \
                 with a durable task store it may be running elsewhere"
            ),
        );
    }

    // Try every non-terminal state, not a guessed one. The task's own driver advances it
    // concurrently — `resolve_task` creates it `submitted` and `start_run` registers the
    // cancel token *before* the driver swaps to `working` — so the state read above may
    // already be stale by the time the swap runs. Walking `NON_TERMINAL` also means a
    // state added later cannot be silently skipped here.
    let mut swapped = Ok(false);
    for from in TaskState::NON_TERMINAL {
        swapped = state
            .tasks
            .update_state(&task_id, *from, TaskState::Canceled)
            .await;
        match swapped {
            // Won the swap, or the store itself failed: either way, stop.
            Ok(true) | Err(_) => break,
            // Not in this state; try the next one.
            Ok(false) => {}
        }
    }

    match swapped {
        // Refused from every non-terminal state: the run reached its own terminal
        // first. Leave whatever it wrote alone.
        Ok(false) => rpc_err(
            id,
            rpc_error::TASK_NOT_CANCELABLE,
            format!("task {task_id} reached a terminal state before it could be cancelled"),
        ),
        Ok(true) => match state.tasks.get(&task_id).await {
            Ok(Some(task)) => rpc_ok(id, task),
            Ok(None) => rpc_err(
                id,
                rpc_error::INTERNAL_ERROR,
                "the task disappeared while it was being cancelled",
            ),
            Err(e) => rpc_err(id, rpc_error::INTERNAL_ERROR, e.to_string()),
        },
        Err(e) => rpc_err(id, rpc_error::INTERNAL_ERROR, e.to_string()),
    }
}

// ── Task resolution ───────────────────────────────────────────────────────────

/// A failure that still needs the request's JSON-RPC id to become a response.
struct RpcFailure {
    /// A2A-specification error code.
    code: i32,
    /// Human-readable description.
    message: String,
}

impl RpcFailure {
    /// Attach the request id and render the error response.
    fn into_rpc(self, id: Value) -> Response {
        rpc_err(id, self.code, self.message)
    }
}

/// Resolve the task this request addresses, creating one when no `taskId` was supplied.
///
/// Implements §5.3's inbound-`taskId` table: absent mints a new task, a known
/// non-terminal task is continued, a known terminal task is `-32602` (it cannot take
/// more input), and an unknown id is `-32001`.
async fn resolve_task<Ctx: Send + Sync + 'static>(
    state: &AppState<Ctx>,
    inbound: &Option<String>,
    context_id: &str,
) -> Result<String, RpcFailure> {
    let Some(existing) = inbound else {
        let task_id = Uuid::new_v4().to_string();
        let task = Task {
            id: task_id.clone(),
            context_id: context_id.to_owned(),
            status: TaskStatus {
                state: TaskState::Submitted,
                timestamp: now_rfc3339(),
            },
            artifacts: vec![],
            kind: TaskKind::Task,
        };
        state.tasks.create(task).await.map_err(|e| RpcFailure {
            code: rpc_error::INTERNAL_ERROR,
            message: e.to_string(),
        })?;
        return Ok(task_id);
    };

    match state.tasks.get(existing).await {
        Ok(Some(task)) if task.status.state.is_terminal() => Err(RpcFailure {
            code: rpc_error::INVALID_PARAMS,
            message: format!(
                "task {existing} is in terminal state {:?} and cannot accept more input",
                task.status.state
            ),
        }),
        Ok(Some(_)) => Ok(existing.clone()),
        Ok(None) => Err(RpcFailure {
            code: rpc_error::TASK_NOT_FOUND,
            message: format!("task not found: {existing}"),
        }),
        Err(e) => Err(RpcFailure {
            code: rpc_error::INTERNAL_ERROR,
            message: e.to_string(),
        }),
    }
}

// ── The run driver ────────────────────────────────────────────────────────────

/// Build the run context and spawn the detached driver for a task.
///
/// Returns the driver's join handle. `message/send` awaits it; `message/stream` does
/// not, streaming the store's event log instead.
///
/// The run is owned by a **detached** task so the runner's finalize step (and with it
/// the session write) always happens, exactly as in `crate::invoke`. What is
/// deliberately *absent* is a drop-guard tying cancellation to a response — see the
/// [module docs](self).
async fn start_run<Ctx: Send + Sync + 'static>(
    state: &AppState<Ctx>,
    parts: &axum::http::request::Parts,
    session_id: Option<String>,
    task_id: &str,
    context_id: &str,
    text: String,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let session = state
        .sessions
        .session(SessionKey::new(None, session_id.as_deref()))
        .await
        .map_err(|e| e.to_string())?;

    let cancel = CancellationToken::new();
    let ctx = state
        .context
        .build(parts, session, cancel.clone())
        .await
        .map_err(|e| e.to_string())?;
    let ctx = crate::invoke::restrict_unsupported_run_features(ctx);

    let run = state.cancels.register(task_id.to_owned(), cancel);
    // No statement between the two calls can fail, so each entry has its guard.
    let registration = state.cancels.remove_on_drop(task_id.to_owned(), run);

    let input = AgentInput::from_user_text(text);
    let runner = Arc::clone(&state.runner);
    let agent = Arc::clone(&state.agent);
    let run_config = state.run_config.clone();
    let tasks = Arc::clone(&state.tasks);
    let cancels = Arc::clone(&state.cancels);
    let task_id = task_id.to_owned();
    let context_id = context_id.to_owned();

    Ok(tokio::spawn(async move {
        // Drops after the last append, also when the run panics.
        let _registration = registration;
        let driver = drive(
            runner,
            agent,
            Arc::clone(&tasks),
            ctx,
            input,
            run_config,
            task_id.clone(),
            context_id.clone(),
        );
        if AssertUnwindSafe(driver).catch_unwind().await.is_err() {
            // The panic text can hold message text, so the log does not have it.
            tracing::error!(
                target: "paigasus::runtime_agentcore::a2a",
                task_id = %task_id,
                "a2a run panicked"
            );
            // A newer run of the task owns its end. A run that registers after this
            // check can still lose the task, as a run that starts just before the older
            // one ends can.
            if !cancels.is_replaced(&task_id, run) {
                fail_task(&tasks, &task_id, &context_id).await;
            }
        }
    }))
}

/// Run the agent, translating its events into the task's A2A event log.
#[allow(clippy::too_many_arguments)]
async fn drive<Ctx: Send + Sync + 'static>(
    runner: Arc<dyn paigasus_helikon_core::Runner<Ctx>>,
    agent: Arc<dyn paigasus_helikon_core::Agent<Ctx>>,
    tasks: Arc<dyn crate::TaskStore>,
    ctx: paigasus_helikon_core::RunContext<Ctx>,
    input: AgentInput,
    run_config: paigasus_helikon_core::RunConfig,
    task_id: String,
    context_id: String,
) {
    // `submitted` -> `working`, and announce it. A task continued via an inbound
    // `taskId` is already `working`, so a refused swap is expected, not an error.
    let _ = tasks
        .update_state(&task_id, TaskState::Submitted, TaskState::Working)
        .await;
    append(
        &tasks,
        &task_id,
        status_update(&task_id, &context_id, TaskState::Working, false),
    )
    .await;

    let mut events = match runner
        .run_streamed(agent.as_ref(), ctx, input, run_config)
        .await
    {
        Ok(streaming) => streaming.events,
        Err(e) => futures_util::stream::iter(vec![AgentEvent::RunFailed {
            error: e.to_string(),
        }])
        .boxed(),
    };

    // A cut run can end at the path of a branch, so each run has its own tracker.
    let mut tracker = BranchTracker::new();
    let mut ledger = BranchLedger::new();
    // True after the first delta with text.
    let mut streamed = false;
    let mut texts = ArtifactTexts::default();
    let mut outcome = TaskState::Completed;

    while let Some(ev) = events.next().await {
        if tracker.observe(&ev) {
            continue;
        }
        let path = tracker.path();
        let message;
        let text = match &ev {
            AgentEvent::TokenDelta { text } => {
                ledger.push(path, text);
                streamed |= !text.is_empty();
                text.as_str()
            }
            AgentEvent::MessageOutput { item } => {
                message = assistant_text(item);
                missing_text(&mut ledger, streamed, path, item, &message)
            }
            AgentEvent::RunFailed { error } => {
                outcome = TaskState::Failed;
                tracing::debug!(
                    target: "paigasus::runtime_agentcore::a2a",
                    task_id = %task_id,
                    error = %error,
                    "a2a run failed"
                );
                ""
            }
            _ => "",
        };
        if !text.is_empty() {
            let artifact = texts.push(artifact_id(path), text);
            // The store can refuse a frame, and then no client gets it. So the next frame
            // replaces the artifact with its full text.
            let chunk = if artifact.known { text } else { &artifact.text };
            let accepted = append(
                &tasks,
                &task_id,
                artifact_update(&task_id, &context_id, &artifact.id, chunk, artifact.known),
            )
            .await;
            artifact.known = accepted;
        }
        ledger.note(path, &ev);
    }

    // The store refused the last frame of these artifacts, and no later frame has the text.
    for artifact in texts.0.iter().filter(|artifact| !artifact.known) {
        append(
            &tasks,
            &task_id,
            artifact_update(&task_id, &context_id, &artifact.id, &artifact.text, false),
        )
        .await;
    }

    if !texts.0.is_empty() {
        let stored = match tasks.get(&task_id).await {
            Ok(task) => task.map(|task| task.artifacts).unwrap_or_default(),
            // The artifacts of an earlier run are lost here. But with no write, the task would
            // miss the answer of this run, which the client asked for.
            Err(e) => {
                tracing::debug!(
                    target: "paigasus::runtime_agentcore::a2a",
                    task_id = %task_id,
                    error = %e,
                    "could not read the task, so the artifacts of an earlier run are lost"
                );
                Vec::new()
            }
        };
        if let Err(e) = tasks
            .set_artifacts(&task_id, texts.replace_in(stored))
            .await
        {
            tracing::debug!(
                target: "paigasus::runtime_agentcore::a2a",
                task_id = %task_id,
                error = %e,
                "could not store task artifacts"
            );
        }
    }

    // Honour a lost CAS: `tasks/cancel` may already have written `canceled`, and this
    // run must not overwrite it. The final frame reports whatever state actually won.
    let _ = tasks
        .update_state(&task_id, TaskState::Working, outcome)
        .await;
    append_final_status(&tasks, &task_id, &context_id, outcome).await;
}

/// End the task of a run that panicked.
///
/// Each state that is not terminal becomes `failed`. The caller makes sure that no
/// newer run of the task is live here. So no other driver moves the task out of such a
/// state, and a subscription to it would never end. A refused swap from
/// all of them keeps the terminal state, for example `canceled`.
async fn fail_task(tasks: &Arc<dyn crate::TaskStore>, task_id: &str, context_id: &str) {
    for from in TaskState::NON_TERMINAL {
        let swapped = tasks.update_state(task_id, *from, TaskState::Failed).await;
        // Won the swap, or the store itself failed: either way, stop.
        if !matches!(swapped, Ok(false)) {
            break;
        }
    }
    append_final_status(tasks, task_id, context_id, TaskState::Failed).await;
}

/// Append the final status frame with the state that the store holds. `outcome` is
/// the state for a store that cannot give the task.
async fn append_final_status(
    tasks: &Arc<dyn crate::TaskStore>,
    task_id: &str,
    context_id: &str,
    outcome: TaskState,
) {
    let final_state = tasks
        .get(task_id)
        .await
        .ok()
        .flatten()
        .map_or(outcome, |t| t.status.state);

    append(
        tasks,
        task_id,
        status_update(task_id, context_id, final_state, true),
    )
    .await;
}

/// Append one event to the task log, logging rather than propagating a store failure —
/// the run itself has already happened and must not be abandoned over a bookkeeping
/// error. `true` if the store accepted the event.
async fn append(tasks: &Arc<dyn crate::TaskStore>, task_id: &str, payload: Value) -> bool {
    let appended = tasks
        .append_event(task_id, crate::TaskEvent { seq: 0, payload })
        .await;
    if let Err(e) = &appended {
        tracing::debug!(
            target: "paigasus::runtime_agentcore::a2a",
            task_id = %task_id,
            error = %e,
            "could not append task event"
        );
    }
    appended.is_ok()
}

/// The assistant text carried by a `MessageOutput` item, if any.
fn assistant_text(item: &Item) -> String {
    match item {
        Item::AssistantMessage { content, .. } => content
            .iter()
            .filter_map(|c| match c {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect(),
        _ => String::new(),
    }
}

/// The part of a finished message that the client does not have. `text` is the
/// assistant text of `item`. `streamed` is true if the run gave a delta with text.
///
/// A message with no text, for example one with only provider data, does not go to
/// the ledger.
fn missing_text<'a>(
    ledger: &mut BranchLedger,
    streamed: bool,
    path: &[String],
    item: &Item,
    text: &'a str,
) -> &'a str {
    let Item::AssistantMessage { agent, .. } = item else {
        return "";
    };
    if text.is_empty() {
        return "";
    }
    match ledger.finish(path, text, agent.as_deref()) {
        Finished::Complete => "",
        Finished::Rest { from } => &text[from..],
        // The texts that it repeats are in the artifacts of the branches.
        Finished::Answer { .. } => text,
        // The artifact has the repeated texts already, if the run streamed them.
        Finished::Summary if streamed => "",
        Finished::Summary => text,
    }
}

/// The id of the artifact for a branch path. It is stable, so a loop, a second run and a
/// replay use the same artifact. The escapes keep the ids of different paths different.
fn artifact_id(path: &[String]) -> String {
    let mut id = RUN_ARTIFACT.to_owned();
    for key in path {
        id.push('/');
        id.push_str(&key.replace('%', "%25").replace('/', "%2F"));
    }
    id
}

/// The text of one artifact of a run.
struct ArtifactText {
    id: String,
    text: String,
    /// The store accepted the last frame of the artifact, so a client can have all of
    /// `text`.
    known: bool,
}

/// The artifacts of one run, in the order of the first text.
#[derive(Default)]
struct ArtifactTexts(Vec<ArtifactText>);

impl ArtifactTexts {
    /// Add `text` to the artifact `id`, and give the artifact.
    fn push(&mut self, id: String, text: &str) -> &mut ArtifactText {
        let at = self.0.iter().position(|artifact| artifact.id == id);
        let at = at.unwrap_or_else(|| {
            self.0.push(ArtifactText {
                id,
                text: String::new(),
                known: false,
            });
            self.0.len() - 1
        });
        let artifact = &mut self.0[at];
        artifact.text.push_str(text);
        artifact
    }

    /// Put the artifacts of this run into those of the earlier runs, as a client does
    /// with the live frames. The artifact of the run itself comes first.
    fn replace_in(self, mut artifacts: Vec<Artifact>) -> Vec<Artifact> {
        // Earlier releases stored a random id, and no frame can replace such an artifact.
        artifacts.retain(|artifact| {
            artifact
                .artifact_id
                .strip_prefix(RUN_ARTIFACT)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        for ArtifactText { id, text, .. } in self.0 {
            let new = Artifact {
                artifact_id: id.clone(),
                name: id,
                parts: vec![Part::Text { text }],
            };
            match artifacts
                .iter_mut()
                .find(|old| old.artifact_id == new.artifact_id)
            {
                Some(old) => *old = new,
                None => artifacts.push(new),
            }
        }
        // The sort is stable, so the branches keep their order.
        artifacts.sort_by_key(|artifact| artifact.artifact_id != RUN_ARTIFACT);
        artifacts
    }
}

/// An A2A `status-update` streaming event.
fn status_update(task_id: &str, context_id: &str, state: TaskState, final_frame: bool) -> Value {
    json!({
        "taskId": task_id,
        "contextId": context_id,
        "kind": "status-update",
        "status": {
            "state": state,
            "timestamp": now_rfc3339(),
        },
        "final": final_frame,
    })
}

/// An A2A `artifact-update` streaming event carrying one text chunk. `append: false`
/// creates or replaces the artifact.
fn artifact_update(
    task_id: &str,
    context_id: &str,
    artifact_id: &str,
    text: &str,
    append: bool,
) -> Value {
    json!({
        "taskId": task_id,
        "contextId": context_id,
        "kind": "artifact-update",
        "artifact": {
            "artifactId": artifact_id,
            "name": artifact_id,
            "parts": [{"kind": "text", "text": text}],
        },
        "append": append,
        "lastChunk": false,
    })
}

// ── Response helpers ──────────────────────────────────────────────────────────

/// Decode a method's params, turning both "absent" and "wrong shape" into one message.
fn parse_params<T: serde::de::DeserializeOwned>(params: Option<Value>) -> Result<T, String> {
    let params = params.ok_or_else(|| "missing params".to_owned())?;
    serde_json::from_value(params).map_err(|e| format!("invalid params: {e}"))
}

/// A successful JSON-RPC response on HTTP 200.
fn rpc_ok<T: serde::Serialize>(id: Value, result: T) -> Response {
    let value = match serde_json::to_value(result) {
        Ok(v) => v,
        Err(e) => {
            return rpc_err(id, rpc_error::INTERNAL_ERROR, e.to_string());
        }
    };
    Json(JsonRpcResponse::result(id, value)).into_response()
}

/// A JSON-RPC error response on HTTP 200 — see the [module docs](self).
fn rpc_err(id: Value, code: i32, message: impl Into<String>) -> Response {
    Json(JsonRpcResponse::error(id, code, message)).into_response()
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use async_trait::async_trait;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use futures_util::stream::{self, BoxStream, StreamExt as _};
    use paigasus_helikon_core::{
        Agent, AgentError, AgentEvent, AgentInput, ContentPart, GraphAgent, Item, RunConfig,
        RunContext, RunError, RunResult, RunResultStreaming, Runner, TokenUsage,
    };
    use tower::ServiceExt as _;

    use super::artifact_id;
    use crate::{AgentCoreServer, TaskStore as _};

    /// Echoes the user's text back as a single assistant message.
    struct EchoAgent;

    #[async_trait]
    impl Agent<()> for EchoAgent {
        fn name(&self) -> &str {
            "echo"
        }
        fn description(&self) -> &str {
            "test-only echo agent"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            let text = input
                .messages
                .iter()
                .filter_map(|i| match i {
                    Item::UserMessage { content } => Some(
                        content
                            .iter()
                            .filter_map(|c| match c {
                                ContentPart::Text { text } => Some(text.clone()),
                                _ => None,
                            })
                            .collect::<String>(),
                    ),
                    _ => None,
                })
                .next_back()
                .unwrap_or_default();
            Ok(stream::iter(vec![
                AgentEvent::MessageOutput {
                    item: Item::AssistantMessage {
                        content: vec![ContentPart::Text { text }],
                        agent: Some("echo".to_owned()),
                    },
                },
                AgentEvent::RunCompleted {
                    usage: TokenUsage::default(),
                },
            ])
            .boxed())
        }
    }

    fn server() -> AgentCoreServer<()> {
        AgentCoreServer::builder()
            .agent(Arc::new(EchoAgent))
            .with_default_context()
            .build()
            .expect("server builds")
    }

    /// POST one JSON-RPC body at the A2A router and return the parsed response.
    async fn post_rpc(server: &AgentCoreServer<()>, body: &str) -> serde_json::Value {
        let resp = server
            .a2a_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    const SEND_HI: &str = r#"{"jsonrpc":"2.0","id":"req-001","method":"message/send",
        "params":{"message":{"role":"user","parts":[{"kind":"text","text":"hi"}],
        "messageId":"m1"}}}"#;

    #[tokio::test]
    async fn message_send_returns_a_completed_task_with_artifacts() {
        let v = post_rpc(&server(), SEND_HI).await;
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], "req-001");
        assert_eq!(v["result"]["kind"], "task");
        assert_eq!(v["result"]["status"]["state"], "completed");
        assert!(v["result"]["artifacts"][0]["parts"][0]["text"].is_string());
        assert!(v["result"]["id"].is_string());
        assert!(v["result"]["contextId"].is_string());
    }

    #[tokio::test]
    async fn tasks_get_returns_a_task_created_by_message_send() {
        let s = server();
        let sent = post_rpc(&s, SEND_HI).await;
        let id = sent["result"]["id"].as_str().unwrap();
        let got = post_rpc(
            &s,
            &format!(r#"{{"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{{"id":"{id}"}}}}"#),
        )
        .await;
        assert_eq!(got["result"]["id"], id);
        assert_eq!(
            got["result"]["artifacts"][0]["parts"][0]["text"], "hi",
            "a later get must report the same artifacts the send returned"
        );
    }

    #[tokio::test]
    async fn tasks_get_on_an_unknown_id_is_task_not_found() {
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/get","params":{"id":"nope"}}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32001);
    }

    #[tokio::test]
    async fn an_unknown_method_is_method_not_found() {
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"does/notExist"}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn a_malformed_body_is_a_parse_error() {
        let v = post_rpc(&server(), "not json").await;
        assert_eq!(v["error"]["code"], -32700);
    }

    #[tokio::test]
    async fn a_non_two_point_zero_envelope_is_an_invalid_request() {
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"1.0","id":1,"method":"message/send"}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32600);
    }

    #[tokio::test]
    async fn a_non_text_part_is_content_type_not_supported() {
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"message/send",
            "params":{"message":{"role":"user",
            "parts":[{"kind":"file","file":{"uri":"s3://x"}}],"messageId":"m"}}}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32005);
    }

    #[tokio::test]
    async fn push_notification_and_extended_card_methods_answer_explicitly() {
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/pushNotificationConfig/set"}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32003);
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"agent/authenticatedExtendedCard"}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32004);
        // Both published spellings must land on the same deliberate answer, since an
        // unmatched name would fall through to an indistinguishable -32601.
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"agent/getAuthenticatedExtendedCard"}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32004);
    }

    /// A JSON-RPC error rides an HTTP 200, per the A2A specification. AWS's platform
    /// returns real status codes instead; that is platform behaviour, not ours.
    #[tokio::test]
    async fn json_rpc_errors_ride_an_http_200() {
        let resp = server()
            .a2a_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"nope"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    /// Streams a token delta, pauses, then completes — long enough that a test can drop
    /// the response while the run is still in flight.
    struct SlowAgent;

    #[async_trait]
    impl Agent<()> for SlowAgent {
        fn name(&self) -> &str {
            "slow"
        }
        fn description(&self) -> &str {
            "test-only agent that pauses mid-run"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            Ok(stream::once(async {
                AgentEvent::TokenDelta {
                    text: "partial".to_owned(),
                }
            })
            .chain(stream::once(async {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                AgentEvent::RunCompleted {
                    usage: TokenUsage::default(),
                }
            }))
            .boxed())
        }
    }

    /// POST a JSON-RPC body and return the raw SSE body text.
    async fn post_sse(server: &AgentCoreServer<()>, body: &str) -> String {
        let resp = server
            .a2a_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    /// Parse every `data:` line of an SSE body into JSON.
    fn sse_frames(body: &str) -> Vec<serde_json::Value> {
        body.lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .map(|d| serde_json::from_str(d).expect("each data: frame is JSON"))
            .collect()
    }

    /// Check that each frame is a JSON-RPC response with `id`, and return the events.
    fn frame_results(body: &str, id: serde_json::Value) -> Vec<serde_json::Value> {
        sse_frames(body)
            .into_iter()
            .map(|mut f| {
                assert_eq!(f["jsonrpc"], "2.0", "frame: {f}");
                assert_eq!(f["id"], id, "frame: {f}");
                assert!(f.get("error").is_none(), "frame: {f}");
                let result = f["result"].take();
                assert!(result.is_object(), "no `result` object in the frame");
                result
            })
            .collect()
    }

    #[tokio::test]
    async fn message_stream_emits_status_then_artifact_then_final_status() {
        let body = post_sse(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"message/stream",
            "params":{"message":{"role":"user","parts":[{"kind":"text","text":"hi"}],
            "messageId":"m1"}}}"#,
        )
        .await;
        let events = frame_results(&body, serde_json::json!(1));
        assert!(!events.is_empty(), "body: {body}");

        assert_eq!(events[0]["kind"], "status-update");
        assert_eq!(events[0]["status"]["state"], "working");
        assert_eq!(events[0]["final"], false);

        assert!(
            events.iter().any(|f| f["kind"] == "artifact-update"),
            "expected an artifact-update, got {events:?}"
        );

        let last = events.last().unwrap();
        assert_eq!(last["kind"], "status-update");
        assert_eq!(last["status"]["state"], "completed");
        assert_eq!(last["final"], true);
    }

    #[tokio::test]
    async fn resubscribe_replays_a_completed_task_from_the_start() {
        let s = server();
        let sent = post_rpc(&s, SEND_HI).await;
        let id = sent["result"]["id"].as_str().unwrap();

        let body = post_sse(
            &s,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tasks/resubscribe","params":{{"id":"{id}"}}}}"#
            ),
        )
        .await;
        let events = frame_results(&body, serde_json::json!(2));
        assert!(!events.is_empty(), "a completed task replays its log");
        let last = events.last().unwrap();
        assert_eq!(last["kind"], "status-update");
        assert_eq!(last["final"], true, "the replayed stream terminates");
    }

    /// The envelope is made when a frame is sent: each request gets its own id, and
    /// the stored event log keeps the bare events.
    #[tokio::test]
    async fn each_stream_uses_the_id_of_its_own_request() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        let s = AgentCoreServer::builder()
            .agent(Arc::new(EchoAgent))
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");

        let body = post_sse(
            &s,
            r#"{"jsonrpc":"2.0","id":"first","method":"message/stream",
            "params":{"message":{"role":"user","parts":[{"kind":"text","text":"hi"}],
            "messageId":"m1"}}}"#,
        )
        .await;
        let first = frame_results(&body, serde_json::json!("first"));
        let task_id = first[0]["taskId"].as_str().expect("a task id").to_owned();

        let body = post_sse(
            &s,
            &format!(
                r#"{{"jsonrpc":"2.0","id":"second","method":"tasks/resubscribe","params":{{"id":"{task_id}"}}}}"#
            ),
        )
        .await;
        let second = frame_results(&body, serde_json::json!("second"));
        assert_eq!(second, first, "the replay carries the same events");

        let stored: Vec<serde_json::Value> = store
            .subscribe(&task_id, 0)
            .await
            .unwrap()
            .map(|ev| ev.payload)
            .collect()
            .await;
        assert_eq!(stored, first, "the stored log holds the bare events");
    }

    /// A client of the official A2A SDK for 0.3 reads a complete stream.
    ///
    /// The test needs `uv` and network access to PyPI, and CI does not set it up.
    /// Thus it runs only with `HELIKON_A2A_SDK_IT=1`.
    #[tokio::test]
    async fn the_official_a2a_sdk_client_reads_a_complete_stream() {
        if std::env::var("HELIKON_A2A_SDK_IT").as_deref() != Ok("1") {
            eprintln!("SKIP: set HELIKON_A2A_SDK_IT=1 to run the A2A SDK client test");
            return;
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let s = AgentCoreServer::builder()
            .agent(Arc::new(script(two_branches())))
            .with_default_context()
            .agent_card_url(format!("{base_url}/"))
            .build()
            .expect("server builds");
        let router = s.a2a_router();
        let serving = tokio::spawn(async move { axum::serve(listener, router).await });

        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/a2a/testdata/sdk_client.py"
        );
        let output = tokio::task::spawn_blocking(move || {
            std::process::Command::new("uv")
                .args(["run", "--no-project", "--python", "3.13"])
                // Pin the SDK, and stop later releases of its dependencies.
                .args(["--exclude-newer", "2026-12-27T00:00:00Z"])
                .args(["--with", "a2a-sdk==0.3.26", "python", "-I", script])
                .arg(base_url)
                .output()
        })
        .await
        .unwrap()
        .expect("`uv` runs");
        serving.abort();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        println!("{stdout}");
        assert!(
            output.status.success(),
            "stdout: {stdout}\nstderr: {stderr}"
        );
        let artifacts: Vec<serde_json::Value> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("artifact "))
            .map(|artifact| serde_json::from_str(artifact).expect("an artifact line is JSON"))
            .collect();
        assert_eq!(
            artifacts,
            [
                serde_json::json!(["agent_response/a", "Hello"]),
                serde_json::json!(["agent_response/b", "World"]),
                serde_json::json!(["agent_response", r#"{"a":"Hello","b":"World"}"#]),
            ]
        );
    }

    #[tokio::test]
    async fn resubscribe_on_an_unknown_task_is_task_not_found() {
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/resubscribe","params":{"id":"ghost"}}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32001);
    }

    /// Regression for the disconnect semantics: dropping a `message/stream` response
    /// must leave the task reachable and NOT cancelled, or `tasks/resubscribe` could
    /// only ever find cancelled tasks.
    #[tokio::test]
    async fn dropping_a_stream_leaves_the_task_resubscribable() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        store
            .create(crate::Task {
                id: "streamed".to_owned(),
                context_id: "ctx".to_owned(),
                status: crate::TaskStatus {
                    state: crate::TaskState::Working,
                    timestamp: "2026-08-08T00:00:00Z".to_owned(),
                },
                artifacts: vec![],
                kind: crate::TaskKind::Task,
            })
            .await
            .unwrap();
        let s = AgentCoreServer::builder()
            .agent(Arc::new(SlowAgent))
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");

        // Drop the response without reading its body — a client disconnecting mid-stream.
        let resp = s
            .a2a_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":1,"method":"message/stream",
                        "params":{"message":{"role":"user",
                        "parts":[{"kind":"text","text":"hi"}],
                        "messageId":"m","taskId":"streamed"}}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        drop(resp);

        // The detached driver must still reach its terminal.
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            let state = store.get("streamed").await.unwrap().unwrap().status.state;
            assert_ne!(
                state,
                crate::TaskState::Canceled,
                "a disconnect must never cancel an A2A task"
            );
            if state == crate::TaskState::Completed {
                return;
            }
        }
        panic!("the detached driver never completed the task after the client disconnected");
    }

    /// The happy path: a live run, cancelled through a task id known up front.
    /// The id has to be seeded rather than minted, because `message/stream`
    /// returns an SSE body and never reports the task id in its headers.
    #[tokio::test]
    async fn cancelling_a_live_task_reports_canceled() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        store
            .create(crate::Task {
                id: "live".to_owned(),
                context_id: "ctx".to_owned(),
                status: crate::TaskStatus {
                    state: crate::TaskState::Working,
                    timestamp: "2026-08-08T00:00:00Z".to_owned(),
                },
                artifacts: vec![],
                kind: crate::TaskKind::Task,
            })
            .await
            .unwrap();
        let s = AgentCoreServer::builder()
            .agent(Arc::new(SlowAgent))
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");

        let resp = s
            .a2a_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":1,"method":"message/stream",
                        "params":{"message":{"role":"user",
                        "parts":[{"kind":"text","text":"hi"}],
                        "messageId":"m","taskId":"live"}}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        drop(resp);

        let v = post_rpc(
            &s,
            r#"{"jsonrpc":"2.0","id":2,"method":"tasks/cancel","params":{"id":"live"}}"#,
        )
        .await;
        assert_eq!(
            v["result"]["status"]["state"], "canceled",
            "a live task must cancel: {v}"
        );
    }

    /// Regression (CodeRabbit, PR #186): `resolve_task` creates a task `submitted` and
    /// `start_run` registers its cancel token *before* the driver swaps it to `working`.
    /// A cancel landing in that window used to fire the token, fail the
    /// `working -> canceled` swap, and answer "-32002 reached a terminal state" about a
    /// task that was not terminal — leaving it anything but `canceled`.
    #[tokio::test]
    async fn cancelling_a_task_still_in_submitted_reports_canceled() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        store
            .create(crate::Task {
                id: "pending".to_owned(),
                context_id: "ctx".to_owned(),
                status: crate::TaskStatus {
                    state: crate::TaskState::Submitted,
                    timestamp: "2026-08-08T00:00:00Z".to_owned(),
                },
                artifacts: vec![],
                kind: crate::TaskKind::Task,
            })
            .await
            .unwrap();
        let s = AgentCoreServer::builder()
            .agent(Arc::new(SlowAgent))
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");

        // Register a live token for the task without letting a driver advance it past
        // `submitted` — exactly the window between registration and the first swap.
        s.state_for_a2a().cancels.register(
            "pending".to_owned(),
            paigasus_helikon_core::CancellationToken::new(),
        );

        let v = post_rpc(
            &s,
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/cancel","params":{"id":"pending"}}"#,
        )
        .await;
        assert_eq!(
            v["result"]["status"]["state"], "canceled",
            "a submitted task with a live run must cancel, not report a false error: {v}"
        );
        assert_eq!(
            store.get("pending").await.unwrap().unwrap().status.state,
            crate::TaskState::Canceled,
            "the stored state must reflect the cancellation"
        );
    }

    /// Regression (CodeRabbit round 2, PR #186): `input-required` is non-terminal too.
    /// The round-1 fix added `submitted` but stopped there, so a task in this state
    /// passed the terminal check, had its token fired, failed both swaps, and was left
    /// uncancelled behind a `-32002`. This runtime never produces `input-required`, but
    /// a custom `TaskStore` that models an interrupt seam does — which is the whole
    /// reason the variant exists.
    #[tokio::test]
    async fn cancelling_an_input_required_task_reports_canceled() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        store
            .create(crate::Task {
                id: "waiting".to_owned(),
                context_id: "ctx".to_owned(),
                status: crate::TaskStatus {
                    state: crate::TaskState::InputRequired,
                    timestamp: "2026-08-08T00:00:00Z".to_owned(),
                },
                artifacts: vec![],
                kind: crate::TaskKind::Task,
            })
            .await
            .unwrap();
        let s = AgentCoreServer::builder()
            .agent(Arc::new(SlowAgent))
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");

        s.state_for_a2a().cancels.register(
            "waiting".to_owned(),
            paigasus_helikon_core::CancellationToken::new(),
        );

        let v = post_rpc(
            &s,
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/cancel","params":{"id":"waiting"}}"#,
        )
        .await;
        assert_eq!(
            v["result"]["status"]["state"], "canceled",
            "every non-terminal state must be cancellable: {v}"
        );
        assert_eq!(
            store.get("waiting").await.unwrap().unwrap().status.state,
            crate::TaskState::Canceled
        );
    }

    #[tokio::test]
    async fn cancelling_an_unknown_task_is_task_not_found() {
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/cancel","params":{"id":"ghost"}}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32001);
    }

    #[tokio::test]
    async fn cancelling_a_terminal_task_is_not_cancelable() {
        let s = server();
        let sent = post_rpc(&s, SEND_HI).await;
        let id = sent["result"]["id"].as_str().unwrap();
        let v = post_rpc(
            &s,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tasks/cancel","params":{{"id":"{id}"}}}}"#
            ),
        )
        .await;
        assert_eq!(v["error"]["code"], -32002);
    }

    /// Regression for the CAS race (§5.7): a cancel that loses to a completed run must
    /// report -32002 AND leave the stored state `completed` — never overwrite it.
    #[tokio::test]
    async fn a_cancel_losing_the_race_leaves_the_task_completed() {
        let s = server();
        let sent = post_rpc(&s, SEND_HI).await;
        let id = sent["result"]["id"].as_str().unwrap().to_owned();

        let cancelled = post_rpc(
            &s,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tasks/cancel","params":{{"id":"{id}"}}}}"#
            ),
        )
        .await;
        assert_eq!(cancelled["error"]["code"], -32002);

        let got = post_rpc(
            &s,
            &format!(r#"{{"jsonrpc":"2.0","id":3,"method":"tasks/get","params":{{"id":"{id}"}}}}"#),
        )
        .await;
        assert_eq!(
            got["result"]["status"]["state"], "completed",
            "a losing cancel must not overwrite the run's own terminal state"
        );
    }

    /// A task in the store with no live token (a durable store, another microVM) is not
    /// cancellable from here, and must say so rather than silently succeed.
    #[tokio::test]
    async fn a_task_with_no_live_token_is_not_cancelable() {
        let s = server_with_working_task("orphan").await;
        let v = post_rpc(
            &s,
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/cancel","params":{"id":"orphan"}}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32002);
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("no live run"),
            "the reason must be stated, not implied: {v}"
        );
    }

    /// Seed a non-terminal task directly so an inbound `taskId` has something live to
    /// continue — `message/send` always completes its own task, so a second send
    /// against it would legitimately be refused as terminal.
    async fn server_with_working_task(task_id: &str) -> AgentCoreServer<()> {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        store
            .create(crate::Task {
                id: task_id.to_owned(),
                context_id: "seeded-ctx".to_owned(),
                status: crate::TaskStatus {
                    state: crate::TaskState::Working,
                    timestamp: "2026-08-08T00:00:00Z".to_owned(),
                },
                artifacts: vec![],
                kind: crate::TaskKind::Task,
            })
            .await
            .unwrap();
        AgentCoreServer::builder()
            .agent(Arc::new(EchoAgent))
            .with_default_context()
            .task_store(store)
            .build()
            .expect("server builds")
    }

    #[tokio::test]
    async fn an_inbound_task_id_continues_an_existing_task() {
        let s = server_with_working_task("live-task").await;
        let v = post_rpc(
            &s,
            r#"{"jsonrpc":"2.0","id":1,"method":"message/send",
            "params":{"message":{"role":"user","parts":[{"kind":"text","text":"more"}],
            "messageId":"m2","taskId":"live-task"}}}"#,
        )
        .await;
        assert_eq!(
            v["result"]["id"], "live-task",
            "the run must continue the named task, not mint a new one"
        );
    }

    #[tokio::test]
    async fn an_inbound_task_id_for_a_terminal_task_is_invalid_params() {
        let s = server();
        let sent = post_rpc(&s, SEND_HI).await;
        let id = sent["result"]["id"].as_str().unwrap();
        assert_eq!(sent["result"]["status"]["state"], "completed");
        let v = post_rpc(
            &s,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"message/send",
                "params":{{"message":{{"role":"user","parts":[{{"kind":"text","text":"again"}}],
                "messageId":"m2","taskId":"{id}"}}}}}}"#
            ),
        )
        .await;
        assert_eq!(v["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn an_unknown_inbound_task_id_is_task_not_found() {
        let v = post_rpc(
            &server(),
            r#"{"jsonrpc":"2.0","id":1,"method":"message/send",
            "params":{"message":{"role":"user","parts":[{"kind":"text","text":"hi"}],
            "messageId":"m","taskId":"ghost"}}}"#,
        )
        .await;
        assert_eq!(v["error"]["code"], -32001);
    }

    #[tokio::test]
    async fn the_session_header_wins_over_an_inbound_context_id() {
        let session = "a-session-id-that-is-long-enough-to-pass-validation-000";
        let resp = server()
            .a2a_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("content-type", "application/json")
                    .header("X-Amzn-Bedrock-AgentCore-Runtime-Session-Id", session)
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":1,"method":"message/send",
                        "params":{"message":{"role":"user",
                        "parts":[{"kind":"text","text":"hi"}],
                        "messageId":"m","contextId":"client-proposed"}}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            v["result"]["contextId"], session,
            "the platform header is authoritative over a client-supplied contextId"
        );
    }

    // ── Text that the deltas did not carry ────────────────────────────────────

    /// Yields fixed events. It cancels the run before the event `cancel_at`.
    struct ScriptAgent {
        events: Vec<AgentEvent>,
        cancel_at: Option<usize>,
    }

    #[async_trait]
    impl Agent<()> for ScriptAgent {
        fn name(&self) -> &str {
            "script"
        }
        fn description(&self) -> &str {
            "test-only agent that yields a script"
        }
        async fn run(
            &self,
            ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            let cancel_at = self.cancel_at;
            let token = ctx.cancel().clone();
            Ok(stream::iter(self.events.clone().into_iter().enumerate())
                .map(move |(i, ev)| {
                    if cancel_at == Some(i) {
                        token.cancel();
                    }
                    ev
                })
                .boxed())
        }
    }

    fn delta(text: &str) -> AgentEvent {
        AgentEvent::TokenDelta {
            text: text.to_owned(),
        }
    }

    fn usage() -> AgentEvent {
        AgentEvent::ModelUsage {
            usage: TokenUsage::default(),
        }
    }

    fn message(text: &str, agent: &str) -> AgentEvent {
        AgentEvent::MessageOutput {
            item: Item::AssistantMessage {
                content: vec![ContentPart::Text {
                    text: text.to_owned(),
                }],
                agent: Some(agent.to_owned()),
            },
        }
    }

    /// A message that names no agent.
    fn unnamed(text: &str) -> AgentEvent {
        AgentEvent::MessageOutput {
            item: Item::AssistantMessage {
                content: vec![ContentPart::Text {
                    text: text.to_owned(),
                }],
                agent: None,
            },
        }
    }

    fn updated(agent: &str) -> AgentEvent {
        AgentEvent::AgentUpdated {
            agent: agent.to_owned(),
        }
    }

    /// The marker of the path `path`.
    fn at(path: &[&str]) -> AgentEvent {
        AgentEvent::BranchChanged { path: branch(path) }
    }

    fn branch(path: &[&str]) -> Vec<String> {
        path.iter().map(|key| (*key).to_owned()).collect()
    }

    /// The id, the name and the text of each artifact that a client builds from the live
    /// events. The rule is the one of the A2A SDK: `append: false` creates or replaces the
    /// artifact. The SDK ignores or refuses `append: true` for an unknown id, so that is a
    /// failure here.
    fn live_artifacts(events: &[serde_json::Value]) -> Vec<(String, String, String)> {
        let mut artifacts: Vec<(String, String, String)> = Vec::new();
        for event in events.iter().filter(|e| e["kind"] == "artifact-update") {
            let (id, name, text) = artifact_parts(&event["artifact"]);
            assert_ne!(text, "", "an empty chunk: {event}");
            let known = artifacts.iter_mut().find(|(known, _, _)| *known == id);
            match (event["append"].as_bool().expect("a bool"), known) {
                (true, Some(artifact)) => artifact.2.push_str(&text),
                (true, None) => panic!("`append` for the unknown artifact {id}"),
                (false, Some(artifact)) => *artifact = (id, name, text),
                (false, None) => artifacts.push((id, name, text)),
            }
        }
        artifacts
    }

    /// The id, the name and the text of an artifact with one text part.
    fn artifact_parts(artifact: &serde_json::Value) -> (String, String, String) {
        let parts = artifact["parts"].as_array().expect("the parts");
        assert_eq!(parts.len(), 1, "{artifact}");
        let field = |value: &serde_json::Value| value.as_str().expect("a string").to_owned();
        (
            field(&artifact["artifactId"]),
            field(&artifact["name"]),
            field(&parts[0]["text"]),
        )
    }

    /// Check that the live events and the stored artifacts agree. The stored task has the
    /// artifact of the run itself first. Return the id and the text of each artifact.
    async fn agreed_artifacts(
        server: &AgentCoreServer<()>,
        task_id: &str,
        events: &[serde_json::Value],
    ) -> Vec<(String, String)> {
        let task = post_rpc(
            server,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{{"id":"{task_id}"}}}}"#
            ),
        )
        .await;
        let stored: Vec<_> = task["result"]["artifacts"]
            .as_array()
            .expect("the stored artifacts")
            .iter()
            .map(artifact_parts)
            .collect();
        let mut live = live_artifacts(events);
        live.sort_by_key(|(id, _, _)| id != "agent_response");
        assert_eq!(live, stored, "the live artifacts and the stored artifacts");
        stored
            .into_iter()
            .map(|(id, name, text)| {
                assert_eq!(id, name);
                (id, text)
            })
            .collect()
    }

    const STREAM_HI: &str = r#"{"jsonrpc":"2.0","id":1,"method":"message/stream",
        "params":{"message":{"role":"user","parts":[{"kind":"text","text":"hi"}],
        "messageId":"m1"}}}"#;

    /// Run the agent with `message/stream`. Return the live events, and the id and the
    /// text of each artifact.
    async fn stream_and_artifacts(
        agent: impl Agent<()> + 'static,
    ) -> (Vec<serde_json::Value>, Vec<(String, String)>) {
        let s = AgentCoreServer::builder()
            .agent(Arc::new(agent))
            .with_default_context()
            .build()
            .expect("server builds");
        let body = post_sse(&s, STREAM_HI).await;
        let events = frame_results(&body, serde_json::json!(1));
        let task_id = events[0]["taskId"].as_str().expect("a task id").to_owned();
        let artifacts = agreed_artifacts(&s, &task_id, &events).await;
        (events, artifacts)
    }

    /// Check the id and the text of each artifact, in the frames and in the store.
    async fn assert_artifacts(agent: impl Agent<()> + 'static, expected: &[(&str, &str)]) {
        let (_, artifacts) = stream_and_artifacts(agent).await;
        let artifacts: Vec<(&str, &str)> = artifacts
            .iter()
            .map(|(id, text)| (id.as_str(), text.as_str()))
            .collect();
        assert_eq!(artifacts, expected);
    }

    /// Check that the frames and the one stored artifact both hold `expected`.
    async fn assert_texts(events: Vec<AgentEvent>, cancel_at: Option<usize>, expected: &str) {
        let agent = ScriptAgent { events, cancel_at };
        assert_artifacts(agent, &[("agent_response", expected)]).await;
    }

    fn script(events: Vec<AgentEvent>) -> ScriptAgent {
        ScriptAgent {
            events,
            cancel_at: None,
        }
    }

    #[test]
    fn an_artifact_id_comes_from_the_path() {
        assert_eq!(artifact_id(&[]), "agent_response");
        assert_eq!(artifact_id(&branch(&["a", "b"])), "agent_response/a/b");
        assert_eq!(artifact_id(&branch(&["a/b"])), "agent_response/a%2Fb");
        assert_eq!(artifact_id(&branch(&["a%2Fb"])), "agent_response/a%252Fb");
        // An empty key is not the run itself.
        assert_eq!(artifact_id(&branch(&[""])), "agent_response/");
    }

    /// The events of two parallel branches with mixed deltas, and the answer.
    fn two_branches() -> Vec<AgentEvent> {
        vec![
            at(&["a"]),
            delta("Hel"),
            at(&["b"]),
            delta("Wor"),
            at(&["a"]),
            delta("lo"),
            at(&["b"]),
            delta("ld"),
            at(&["a"]),
            usage(),
            message("Hello", "a"),
            at(&["b"]),
            usage(),
            message("World", "b"),
            at(&[]),
            message(r#"{"a":"Hello","b":"World"}"#, "par"),
        ]
    }

    #[tokio::test]
    async fn two_branches_give_two_artifacts() {
        let expected = [
            ("agent_response", r#"{"a":"Hello","b":"World"}"#),
            ("agent_response/a", "Hello"),
            ("agent_response/b", "World"),
        ];
        assert_artifacts(script(two_branches()), &expected).await;

        let not_streamed = two_branches()
            .into_iter()
            .filter(|ev| !matches!(ev, AgentEvent::TokenDelta { .. }))
            .collect();
        assert_artifacts(script(not_streamed), &expected).await;
    }

    #[tokio::test]
    async fn a_graph_answer_is_in_the_first_artifact() {
        for streamed in [true, false] {
            let node = |text: &str| {
                let mut events = vec![usage(), message(text, "node")];
                if streamed {
                    events.insert(0, delta(text));
                }
                events.push(AgentEvent::RunCompleted {
                    usage: TokenUsage::default(),
                });
                script(events)
            };
            let graph = GraphAgent::builder()
                .name("graph")
                .node("a", node("Draft."))
                .node("b", node("Final."))
                .edge("a", "b")
                .build()
                .expect("the graph is valid");
            assert_artifacts(
                graph,
                &[
                    ("agent_response", "Final."),
                    ("agent_response/a", "Draft."),
                    ("agent_response/b", "Final."),
                ],
            )
            .await;
        }
    }

    #[tokio::test]
    async fn a_branch_with_no_text_gives_no_artifact() {
        let events = vec![
            at(&["quiet"]),
            delta(""),
            usage(),
            message("", "quiet"),
            AgentEvent::ToolCallItem {
                item: Item::ToolCall {
                    call_id: "1".to_owned(),
                    name: "lookup".to_owned(),
                    args: serde_json::json!({}),
                },
            },
            at(&["a"]),
            delta("Hello"),
            usage(),
            message("Hello", "a"),
        ];
        assert_artifacts(script(events), &[("agent_response/a", "Hello")]).await;
    }

    #[tokio::test]
    async fn the_first_frame_creates_the_artifact() {
        let events = vec![delta("Hel"), delta("lo"), usage(), message("Hello!", "a")];
        let (events, _) = stream_and_artifacts(script(events)).await;
        let frames: Vec<serde_json::Value> = events
            .iter()
            .filter(|e| e["kind"] == "artifact-update")
            .cloned()
            .collect();
        let expected: Vec<serde_json::Value> = [("Hel", false), ("lo", true), ("!", true)]
            .iter()
            .map(|(text, append)| {
                serde_json::json!({
                    "taskId": events[0]["taskId"],
                    "contextId": events[0]["contextId"],
                    "kind": "artifact-update",
                    "artifact": {
                        "artifactId": "agent_response",
                        "name": "agent_response",
                        "parts": [{"kind": "text", "text": text}],
                    },
                    "append": append,
                    "lastChunk": false,
                })
            })
            .collect();
        assert_eq!(frames, expected);
    }

    #[tokio::test]
    async fn a_cut_run_has_no_answer_artifact() {
        let agent = ScriptAgent {
            events: vec![
                at(&["a"]),
                delta("Hello"),
                at(&["b"]),
                delta("Wor"),
                usage(),
                message("World", "b"),
            ],
            cancel_at: Some(4),
        };
        assert_artifacts(
            agent,
            &[("agent_response/a", "Hello"), ("agent_response/b", "World")],
        )
        .await;
    }

    /// Yields the next list of events for each run.
    struct RunsAgent(std::sync::Mutex<std::collections::VecDeque<Vec<AgentEvent>>>);

    #[async_trait]
    impl Agent<()> for RunsAgent {
        fn name(&self) -> &str {
            "runs"
        }
        fn description(&self) -> &str {
            "test-only agent with one script for each run"
        }
        async fn run(
            &self,
            _ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            let events = self.0.lock().unwrap().pop_front().expect("one more run");
            Ok(stream::iter(events).boxed())
        }
    }

    /// Do each run on the one `input-required` task `live`, which has `artifacts`. Return
    /// the live events of all runs, and the id and the text of each artifact.
    async fn runs_on_one_task(
        runs: Vec<Vec<AgentEvent>>,
        artifacts: Vec<crate::Artifact>,
    ) -> (Vec<serde_json::Value>, Vec<(String, String)>) {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        seed(store.as_ref(), "live", crate::TaskState::InputRequired).await;
        store.set_artifacts("live", artifacts).await.unwrap();
        let count = runs.len();
        let s = server_on(
            Arc::new(RunsAgent(std::sync::Mutex::new(runs.into()))),
            Arc::clone(&store) as Arc<dyn crate::TaskStore>,
        );
        for _ in 0..count {
            let sent = post_rpc(
                &s,
                r#"{"jsonrpc":"2.0","id":1,"method":"message/send","params":{"message":{
                "role":"user","parts":[{"kind":"text","text":"hi"}],
                "messageId":"m","taskId":"live"}}}"#,
            )
            .await;
            assert_eq!(sent["result"]["id"], "live", "{sent}");
        }
        // A subscription ends only for a terminal task.
        assert!(store
            .update_state(
                "live",
                crate::TaskState::InputRequired,
                crate::TaskState::Completed
            )
            .await
            .unwrap());
        let events: Vec<serde_json::Value> = store
            .subscribe("live", 0)
            .await
            .unwrap()
            .map(|ev| ev.payload)
            .collect()
            .await;
        let artifacts = agreed_artifacts(&s, "live", &events).await;
        (events, artifacts)
    }

    #[tokio::test]
    async fn a_second_run_replaces_the_artifact() {
        let run = |head: &str, tail: &str| {
            vec![
                delta(head),
                delta(tail),
                usage(),
                message(&format!("{head}{tail}"), "a"),
            ]
        };
        let runs = vec![run("Hel", "lo"), run("Wor", "ld")];
        let (events, artifacts) = runs_on_one_task(runs, vec![]).await;
        let appends: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "artifact-update")
            .map(|e| e["append"].as_bool().unwrap())
            .collect();
        assert_eq!(appends, [false, true, false, true]);
        assert_eq!(
            artifacts,
            [("agent_response".to_owned(), "World".to_owned())]
        );
    }

    /// A live client keeps the artifact of a branch that the second run does not have. So
    /// the stored task keeps it too.
    #[tokio::test]
    async fn a_second_run_keeps_the_artifacts_that_it_does_not_replace() {
        let second = vec![
            at(&["c"]),
            message("New", "c"),
            at(&["b"]),
            message("Again", "b"),
        ];
        let (_, artifacts) = runs_on_one_task(vec![two_branches(), second], vec![]).await;
        let artifacts: Vec<(&str, &str)> = artifacts
            .iter()
            .map(|(id, text)| (id.as_str(), text.as_str()))
            .collect();
        assert_eq!(
            artifacts,
            [
                ("agent_response", r#"{"a":"Hello","b":"World"}"#),
                ("agent_response/a", "Hello"),
                ("agent_response/b", "Again"),
                ("agent_response/c", "New"),
            ]
        );
    }

    /// Earlier releases stored a random id that no live frame names.
    #[tokio::test]
    async fn an_artifact_that_no_frame_names_goes_away() {
        let old = crate::Artifact {
            artifact_id: "0b6d7f0e-6f0f-4d3c-8a53-1c1d6a3f2b10".to_owned(),
            name: "agent_response".to_owned(),
            parts: vec![crate::Part::Text {
                text: "old".to_owned(),
            }],
        };
        let (_, artifacts) = runs_on_one_task(vec![vec![message("New", "a")]], vec![old]).await;
        assert_eq!(artifacts, [("agent_response".to_owned(), "New".to_owned())]);
    }

    #[tokio::test]
    async fn a_cut_message_comes_out_in_full() {
        let events = vec![delta("Wor"), usage(), message("World", "a")];
        assert_texts(events, Some(1), "World").await;
    }

    #[tokio::test]
    async fn a_waiting_message_comes_out_after_sibling_deltas() {
        let events = vec![delta("Hel"), usage(), message("World", "a")];
        assert_texts(events, Some(1), "HelWorld").await;
    }

    /// The deltas of the run are longer than the message. The markers show that text is
    /// missing.
    #[tokio::test]
    async fn a_cut_message_after_long_deltas_comes_out_in_full() {
        let agent = ScriptAgent {
            events: vec![
                at(&["b"]),
                delta("Hello"),
                at(&["a"]),
                delta("Wor"),
                usage(),
                message("World", "a"),
            ],
            cancel_at: Some(4),
        };
        assert_artifacts(
            agent,
            &[("agent_response/b", "Hello"), ("agent_response/a", "World")],
        )
        .await;
    }

    #[tokio::test]
    async fn interleaved_deltas_do_not_repeat() {
        let events = vec![
            delta("Hel"),
            delta("Wor"),
            delta("lo"),
            delta("ld"),
            usage(),
            message("Hello", "a"),
            usage(),
            message("World", "b"),
        ];
        assert_texts(events, None, "HelWorlold").await;
    }

    #[tokio::test]
    async fn a_custom_agent_after_a_streaming_agent_is_not_lost() {
        let events = vec![
            delta("Hello"),
            usage(),
            message("Hello", "a"),
            updated("b"),
            message("World", "b"),
        ];
        assert_texts(events, None, "HelloWorld").await;
    }

    #[tokio::test]
    async fn a_graph_answer_comes_once() {
        let events = vec![
            delta("Hello"),
            usage(),
            message("Hello", "sink"),
            message("Hello", "graph"),
        ];
        assert_texts(events, None, "Hello").await;
    }

    #[tokio::test]
    async fn a_summary_stays_out_of_a_streamed_artifact() {
        let events = vec![
            delta("Hello"),
            usage(),
            message("Hello", "a"),
            message(r#"{"a":"Hello"}"#, "par"),
        ];
        assert_texts(events, None, "Hello").await;
    }

    /// The custom agent `b` streams nothing. Its own JSON object has a text of its sibling.
    #[tokio::test]
    async fn an_object_with_the_text_of_a_sibling_comes_out() {
        let object = r#"{"status":"ok"}"#;
        let events = vec![
            at(&["a"]),
            delta("ok"),
            usage(),
            message("ok", "a"),
            at(&["b"]),
            message(object, "b"),
        ];
        let expected = [("agent_response/a", "ok"), ("agent_response/b", object)];
        assert_artifacts(script(events), &expected).await;
    }

    /// The empty value is not the text of another message, so nothing repeats.
    #[tokio::test]
    async fn an_object_with_only_empty_texts_comes_out() {
        let object = r#"{"error":""}"#;
        let events = vec![
            delta("Hello"),
            usage(),
            message("Hello", "a"),
            updated("b"),
            message(object, "b"),
        ];
        assert_texts(events, None, &format!("Hello{object}")).await;
    }

    #[tokio::test]
    async fn a_summary_with_no_deltas_comes_out_as_before() {
        let events = vec![message("Hello", "a"), message(r#"{"a":"Hello"}"#, "par")];
        assert_texts(events, None, r#"Hello{"a":"Hello"}"#).await;
    }

    /// An empty delta gives the client no text, so the summary does not repeat one.
    #[tokio::test]
    async fn a_summary_after_an_empty_delta_comes_out() {
        let events = vec![
            delta(""),
            message("Hello", "a"),
            message(r#"{"a":"Hello"}"#, "par"),
        ];
        assert_texts(events, None, r#"Hello{"a":"Hello"}"#).await;
    }

    #[tokio::test]
    async fn equal_texts_of_a_sequence_both_come_out() {
        let events = vec![message("hi", "a"), updated("b"), message("hi", "b")];
        assert_texts(events, None, "hihi").await;
    }

    #[tokio::test]
    async fn a_wrapper_message_after_a_streaming_agent_comes_out() {
        let events = vec![
            delta("Draft."),
            usage(),
            message("Draft.", "a"),
            updated("b"),
            usage(),
            message("Safe answer.", "b"),
        ];
        assert_texts(events, None, "Draft.Safe answer.").await;
    }

    #[tokio::test]
    async fn a_graph_repeats_no_unnamed_message() {
        let events = vec![
            delta("Balance 42."),
            unnamed("Balance 42."),
            message("Balance 42.", "graph"),
        ];
        assert_texts(events, None, "Balance 42.").await;
    }

    #[tokio::test]
    async fn a_summary_of_unnamed_messages_stays_out() {
        let events = vec![
            delta("Rent."),
            unnamed("Rent."),
            delta("Food."),
            unnamed("Food."),
            message(r#"{"a":"Rent.","b":"Food."}"#, "par"),
        ];
        assert_texts(events, None, "Rent.Food.").await;
    }

    #[tokio::test]
    async fn a_trimmed_message_of_a_custom_agent_does_not_repeat() {
        let events = vec![
            delta("Hello "),
            delta("world\n"),
            message("Hello world", "a"),
        ];
        assert_texts(events, None, "Hello world\n").await;
    }

    #[tokio::test]
    async fn a_wrapper_message_after_a_trimmed_message_comes_out() {
        let events = vec![
            delta("Hello "),
            delta("world\n"),
            message("Hello world", "a"),
            updated("b"),
            usage(),
            message("Safe answer", "b"),
        ];
        assert_texts(events, None, "Hello world\nSafe answer").await;
    }

    #[tokio::test]
    async fn a_streamed_json_object_does_not_repeat() {
        let events = vec![
            delta(r#"{"error":"#),
            delta(r#"""}"#),
            message(r#"{"error":""}"#, "a"),
        ];
        assert_texts(events, None, r#"{"error":""}"#).await;
    }

    #[tokio::test]
    async fn a_corrected_end_of_a_custom_agent_stays_out() {
        let events = vec![delta("Total "), delta("41"), message("Total 42.", "a")];
        assert_texts(events, None, "Total 41").await;
    }

    /// The match for `see` takes the last delta, which is from the sibling. The deltas
    /// that stay cannot give `I see`. Only the `ModelUsage` directly before the second
    /// message shows that nothing is missing.
    #[tokio::test]
    async fn a_model_message_repeats_no_sibling_text() {
        let events = vec![
            delta("se"),
            delta("e"),
            delta("I "),
            delta("see"),
            usage(),
            message("see", "a"),
            usage(),
            message("I see", "b"),
        ];
        assert_texts(events, None, "seeI see").await;
    }

    // ── The end of a live stream ──────────────────────────────────────────────

    /// The longest wait for a condition. It is more than the wait for the driver.
    const BOUND: Duration = Duration::from_secs(60);

    /// The delay of one append in [`SlowStore`].
    const APPEND_DELAY: Duration = Duration::from_millis(20);

    /// An [`InMemoryTaskStore`](crate::InMemoryTaskStore) with a slow append. The
    /// driver is then late with each frame after the task becomes terminal.
    struct SlowStore(crate::InMemoryTaskStore);

    #[async_trait]
    impl crate::TaskStore for SlowStore {
        async fn create(&self, task: crate::Task) -> Result<(), crate::AgentCoreError> {
            self.0.create(task).await
        }
        async fn get(&self, id: &str) -> Result<Option<crate::Task>, crate::AgentCoreError> {
            self.0.get(id).await
        }
        async fn update_state(
            &self,
            id: &str,
            expected: crate::TaskState,
            next: crate::TaskState,
        ) -> Result<bool, crate::AgentCoreError> {
            self.0.update_state(id, expected, next).await
        }
        async fn set_artifacts(
            &self,
            id: &str,
            artifacts: Vec<crate::Artifact>,
        ) -> Result<(), crate::AgentCoreError> {
            self.0.set_artifacts(id, artifacts).await
        }
        async fn append_event(
            &self,
            id: &str,
            event: crate::TaskEvent,
        ) -> Result<u64, crate::AgentCoreError> {
            tokio::time::sleep(APPEND_DELAY).await;
            self.0.append_event(id, event).await
        }
        async fn subscribe(
            &self,
            id: &str,
            from: u64,
        ) -> Result<BoxStream<'static, crate::TaskEvent>, crate::AgentCoreError> {
            self.0.subscribe(id, from).await
        }
    }

    /// A store that reads the log at the call of `subscribe`. Before the first call
    /// returns, it cancels the run and waits for the driver to end.
    #[derive(Default)]
    struct SnapshotStore {
        inner: crate::InMemoryTaskStore,
        /// The registry of the server, for the first call of `subscribe`.
        cancels: std::sync::Mutex<Option<Arc<crate::a2a::cancel::CancelRegistry>>>,
    }

    #[async_trait]
    impl crate::TaskStore for SnapshotStore {
        async fn create(&self, task: crate::Task) -> Result<(), crate::AgentCoreError> {
            self.inner.create(task).await
        }
        async fn get(&self, id: &str) -> Result<Option<crate::Task>, crate::AgentCoreError> {
            self.inner.get(id).await
        }
        async fn update_state(
            &self,
            id: &str,
            expected: crate::TaskState,
            next: crate::TaskState,
        ) -> Result<bool, crate::AgentCoreError> {
            self.inner.update_state(id, expected, next).await
        }
        async fn set_artifacts(
            &self,
            id: &str,
            artifacts: Vec<crate::Artifact>,
        ) -> Result<(), crate::AgentCoreError> {
            self.inner.set_artifacts(id, artifacts).await
        }
        async fn append_event(
            &self,
            id: &str,
            event: crate::TaskEvent,
        ) -> Result<u64, crate::AgentCoreError> {
            self.inner.append_event(id, event).await
        }
        async fn subscribe(
            &self,
            id: &str,
            from: u64,
        ) -> Result<BoxStream<'static, crate::TaskEvent>, crate::AgentCoreError> {
            let cancels = self.cancels.lock().unwrap().take();
            let Some(cancels) = cancels else {
                return self.inner.subscribe(id, from).await;
            };
            // The task is terminal, so the snapshot ends.
            self.inner
                .update_state(id, crate::TaskState::Working, crate::TaskState::Canceled)
                .await?;
            let snapshot: Vec<_> = self.inner.subscribe(id, from).await?.collect().await;
            let ended = cancels.ended(id).expect("the driver is live");
            assert!(cancels.cancel(id));
            tokio::time::timeout(BOUND, ended.cancelled())
                .await
                .expect("the driver ends in time");
            Ok(stream::iter(snapshot).boxed())
        }
    }

    /// An [`InMemoryTaskStore`](crate::InMemoryTaskStore) that refuses some artifact
    /// frames: bit `n` of the mask is for frame `n`.
    struct RefusingStore {
        inner: crate::InMemoryTaskStore,
        mask: std::sync::atomic::AtomicU32,
    }

    #[async_trait]
    impl crate::TaskStore for RefusingStore {
        async fn create(&self, task: crate::Task) -> Result<(), crate::AgentCoreError> {
            self.inner.create(task).await
        }
        async fn get(&self, id: &str) -> Result<Option<crate::Task>, crate::AgentCoreError> {
            self.inner.get(id).await
        }
        async fn update_state(
            &self,
            id: &str,
            expected: crate::TaskState,
            next: crate::TaskState,
        ) -> Result<bool, crate::AgentCoreError> {
            self.inner.update_state(id, expected, next).await
        }
        async fn set_artifacts(
            &self,
            id: &str,
            artifacts: Vec<crate::Artifact>,
        ) -> Result<(), crate::AgentCoreError> {
            self.inner.set_artifacts(id, artifacts).await
        }
        async fn append_event(
            &self,
            id: &str,
            event: crate::TaskEvent,
        ) -> Result<u64, crate::AgentCoreError> {
            if event.payload["kind"] == "artifact-update" {
                let mask = self.mask.load(std::sync::atomic::Ordering::SeqCst);
                self.mask
                    .store(mask >> 1, std::sync::atomic::Ordering::SeqCst);
                if mask & 1 == 1 {
                    return Err(crate::AgentCoreError::Internal("refused".to_owned()));
                }
            }
            self.inner.append_event(id, event).await
        }
        async fn subscribe(
            &self,
            id: &str,
            from: u64,
        ) -> Result<BoxStream<'static, crate::TaskEvent>, crate::AgentCoreError> {
            self.inner.subscribe(id, from).await
        }
    }

    /// Run four texts with the store that refuses the frames of `mask`. The live frames and
    /// the stored task must agree. Return the text and `append` of each accepted frame.
    async fn frames_with_refusals(mask: u32) -> Vec<(String, bool)> {
        let events = vec![
            delta("Hel"),
            delta("lo"),
            delta(" you"),
            usage(),
            message("Hello you!", "a"),
        ];
        let s = server_on(
            Arc::new(script(events)),
            Arc::new(RefusingStore {
                inner: crate::InMemoryTaskStore::new(8),
                mask: mask.into(),
            }),
        );

        let body = post_sse(&s, STREAM_HI).await;

        let events = frame_results(&body, serde_json::json!(1));
        assert_final(&events, "completed");
        let task_id = events[0]["taskId"].as_str().expect("a task id");
        assert_eq!(
            agreed_artifacts(&s, task_id, &events).await,
            [("agent_response".to_owned(), "Hello you!".to_owned())],
            "mask {mask:04b}"
        );
        events
            .iter()
            .filter(|e| e["kind"] == "artifact-update")
            .map(|e| {
                let text = artifact_parts(&e["artifact"]).2;
                (text, e["append"].as_bool().expect("a bool"))
            })
            .collect()
    }

    #[tokio::test]
    async fn the_frame_after_a_refused_frame_has_the_full_text() {
        let cases: [(u32, &[(&str, bool)]); 3] = [
            (0b0001, &[("Hello", false), (" you", true), ("!", true)]),
            (0b0010, &[("Hel", false), ("Hello you", false), ("!", true)]),
            (
                0b1000,
                &[
                    ("Hel", false),
                    ("lo", true),
                    (" you", true),
                    ("Hello you!", false),
                ],
            ),
        ];
        for (mask, expected) in cases {
            let frames = frames_with_refusals(mask).await;
            let frames: Vec<_> = frames.iter().map(|(t, a)| (t.as_str(), *a)).collect();
            assert_eq!(frames, expected, "mask {mask:04b}");
        }
    }

    #[tokio::test]
    async fn no_refused_frame_loses_live_text() {
        for mask in 0..16 {
            frames_with_refusals(mask).await;
        }
    }

    /// Yields these events and waits for the cancel. Then it finishes the message.
    struct CutAgent(Vec<AgentEvent>);

    #[async_trait]
    impl Agent<()> for CutAgent {
        fn name(&self) -> &str {
            "cut"
        }
        fn description(&self) -> &str {
            "test-only agent that waits for a cancel"
        }
        async fn run(
            &self,
            ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            let token = ctx.cancel().clone();
            let after_cancel = stream::once(async move {
                token.cancelled().await;
                stream::iter([usage(), message("World", "a")])
            })
            .flatten();
            Ok(stream::iter(self.0.clone()).chain(after_cancel).boxed())
        }
    }

    /// The deltas of the run are longer than the message. The markers show that text is
    /// missing.
    #[tokio::test(start_paused = true)]
    async fn a_timeout_completes_a_message_after_long_deltas() {
        let s = AgentCoreServer::builder()
            .agent(Arc::new(CutAgent(vec![
                at(&["b"]),
                delta("Hello"),
                at(&["a"]),
                delta("Wor"),
            ])))
            .with_default_context()
            .run_config(RunConfig::default().with_timeout(Duration::from_secs(5)))
            .build()
            .expect("server builds");
        let body = post_sse(&s, STREAM_HI).await;
        let events = frame_results(&body, serde_json::json!(1));
        let texts: Vec<_> = live_artifacts(&events)
            .into_iter()
            .map(|(id, _, text)| (id, text))
            .collect();
        assert_eq!(
            texts,
            [
                ("agent_response/b".to_owned(), "Hello".to_owned()),
                ("agent_response/a".to_owned(), "World".to_owned()),
            ],
            "events: {events:?}"
        );
        assert_final(&events, "failed");
    }

    /// A runner whose event stream never ends, also after a cancel.
    struct HangingRunner;

    #[async_trait]
    impl Runner<()> for HangingRunner {
        async fn run(
            &self,
            _agent: &(dyn Agent<()> + '_),
            _ctx: RunContext<()>,
            _input: AgentInput,
            _config: RunConfig,
        ) -> Result<RunResult, RunError> {
            unimplemented!("A2A uses the streamed run only")
        }
        async fn run_streamed(
            &self,
            _agent: &(dyn Agent<()> + '_),
            _ctx: RunContext<()>,
            _input: AgentInput,
            _config: RunConfig,
        ) -> Result<RunResultStreaming, RunError> {
            Ok(RunResultStreaming::new(
                stream::iter([delta("Wor")])
                    .chain(stream::pending())
                    .boxed(),
            ))
        }
    }

    /// Add a task in `state` to the store.
    async fn seed(store: &dyn crate::TaskStore, task_id: &str, state: crate::TaskState) {
        store
            .create(crate::Task {
                id: task_id.to_owned(),
                context_id: "ctx".to_owned(),
                status: crate::TaskStatus {
                    state,
                    timestamp: "2026-08-08T00:00:00Z".to_owned(),
                },
                artifacts: vec![],
                kind: crate::TaskKind::Task,
            })
            .await
            .unwrap();
    }

    /// A server for `agent` with a [`SlowStore`] that has the working task `live`.
    async fn slow_server(agent: Arc<dyn Agent<()>>) -> (AgentCoreServer<()>, Arc<SlowStore>) {
        let store = Arc::new(SlowStore(crate::InMemoryTaskStore::new(8)));
        seed(store.as_ref(), "live", crate::TaskState::Working).await;
        let server = AgentCoreServer::builder()
            .agent(agent)
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");
        (server, store)
    }

    /// Start `message/stream` on the task `live` and read the body in a task.
    async fn stream_live(server: &AgentCoreServer<()>) -> tokio::task::JoinHandle<String> {
        let resp = server
            .a2a_router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"jsonrpc":"2.0","id":1,"method":"message/stream",
                        "params":{"message":{"role":"user",
                        "parts":[{"kind":"text","text":"hi"}],
                        "messageId":"m","taskId":"live"}}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        tokio::spawn(async move {
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        })
    }

    /// Wait until the store has the first artifact frame of the task `live`.
    async fn first_artifact_frame(store: &dyn crate::TaskStore) {
        let mut events = store.subscribe("live", 0).await.unwrap();
        tokio::time::timeout(BOUND, async {
            while let Some(ev) = events.next().await {
                if ev.payload["kind"] == "artifact-update" {
                    return;
                }
            }
            panic!("the task ended with no artifact frame");
        })
        .await
        .expect("an artifact frame in time");
    }

    async fn cancel_live(server: &AgentCoreServer<()>) {
        let v = post_rpc(
            server,
            r#"{"jsonrpc":"2.0","id":2,"method":"tasks/cancel","params":{"id":"live"}}"#,
        )
        .await;
        assert_eq!(v["result"]["status"]["state"], "canceled", "{v}");
    }

    /// The joined text of the `artifact-update` events.
    fn artifact_text(events: &[serde_json::Value]) -> String {
        events
            .iter()
            .filter(|e| e["kind"] == "artifact-update")
            .map(|e| e["artifact"]["parts"][0]["text"].as_str().unwrap())
            .collect()
    }

    /// Check that the last event is the final status with `state`.
    fn assert_final(events: &[serde_json::Value], state: &str) {
        let last = events.last().expect("at least one event");
        assert_eq!(last["kind"], "status-update", "events: {events:?}");
        assert_eq!(last["status"]["state"], state, "events: {events:?}");
        assert_eq!(last["final"], true, "events: {events:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_stream_ends_with_the_last_status_frame() {
        let (s, store) = slow_server(Arc::new(CutAgent(vec![delta("Wor")]))).await;
        let body = stream_live(&s).await;
        first_artifact_frame(store.as_ref()).await;
        cancel_live(&s).await;

        let body = tokio::time::timeout(BOUND, body).await.unwrap().unwrap();
        let events = frame_results(&body, serde_json::json!(1));
        assert_eq!(artifact_text(&events), "World", "events: {events:?}");
        assert_final(&events, "canceled");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_resubscribe_during_the_cancel_gets_the_last_frame() {
        let (s, store) = slow_server(Arc::new(CutAgent(vec![delta("Wor")]))).await;
        let _first = stream_live(&s).await;
        first_artifact_frame(store.as_ref()).await;
        cancel_live(&s).await;

        let body = tokio::time::timeout(
            BOUND,
            post_sse(
                &s,
                r#"{"jsonrpc":"2.0","id":3,"method":"tasks/resubscribe","params":{"id":"live"}}"#,
            ),
        )
        .await
        .unwrap();
        let events = frame_results(&body, serde_json::json!(3));
        assert_eq!(artifact_text(&events), "World", "events: {events:?}");
        assert_final(&events, "canceled");
    }

    #[tokio::test]
    async fn a_completed_stream_ends_with_the_last_status_frame() {
        let (s, _store) = slow_server(Arc::new(EchoAgent)).await;
        let body = tokio::time::timeout(BOUND, stream_live(&s).await)
            .await
            .unwrap()
            .unwrap();
        let events = frame_results(&body, serde_json::json!(1));
        assert_eq!(artifact_text(&events), "hi", "events: {events:?}");
        assert_final(&events, "completed");
    }

    /// A store can read the log at the call of `subscribe`. The driver can end right
    /// after that read, so the stream must take the signal of the driver before it.
    #[tokio::test]
    async fn a_driver_that_ends_during_the_subscription_loses_no_frame() {
        let store = Arc::new(SnapshotStore::default());
        seed(store.as_ref(), "live", crate::TaskState::Working).await;
        let s = AgentCoreServer::builder()
            .agent(Arc::new(CutAgent(vec![delta("Wor")])))
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");
        *store.cancels.lock().unwrap() = Some(Arc::clone(&s.state_for_a2a().cancels));

        let body = tokio::time::timeout(BOUND, stream_live(&s).await)
            .await
            .unwrap()
            .unwrap();
        let events = frame_results(&body, serde_json::json!(1));
        assert_eq!(artifact_text(&events), "World", "events: {events:?}");
        assert_final(&events, "canceled");
    }

    /// A continued task has the final frame of its first run in the log. That frame
    /// does not end the stream of the second run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_old_final_frame_does_not_end_the_wait_for_the_driver() {
        let (s, store) = slow_server(Arc::new(CutAgent(vec![delta("Wor")]))).await;
        store
            .0
            .append_event(
                "live",
                crate::TaskEvent {
                    seq: 0,
                    payload: serde_json::json!({
                        "kind": "status-update",
                        "status": {"state": "input-required"},
                        "final": true,
                    }),
                },
            )
            .await
            .unwrap();
        let body = stream_live(&s).await;
        first_artifact_frame(store.as_ref()).await;
        cancel_live(&s).await;

        let body = tokio::time::timeout(BOUND, body).await.unwrap().unwrap();
        let events = frame_results(&body, serde_json::json!(1));
        assert_eq!(artifact_text(&events), "World", "events: {events:?}");
        assert_final(&events, "canceled");
    }

    /// Two runs can use one `input-required` task. The final frame of the older run can
    /// then be the last event before the cancel. It does not end the stream.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_final_frame_with_an_open_state_does_not_end_the_stream() {
        let store = Arc::new(SlowStore(crate::InMemoryTaskStore::new(8)));
        seed(store.as_ref(), "live", crate::TaskState::InputRequired).await;
        let s = server_on(
            Arc::new(CutAgent(vec![delta("Wor")])),
            Arc::clone(&store) as Arc<dyn crate::TaskStore>,
        );
        let body = stream_live(&s).await;
        first_artifact_frame(store.as_ref()).await;
        store
            .0
            .append_event(
                "live",
                crate::TaskEvent {
                    seq: 0,
                    payload: super::status_update(
                        "live",
                        "ctx",
                        crate::TaskState::InputRequired,
                        true,
                    ),
                },
            )
            .await
            .unwrap();
        cancel_live(&s).await;

        let body = tokio::time::timeout(BOUND, body).await.unwrap().unwrap();
        let events = frame_results(&body, serde_json::json!(1));
        assert_eq!(artifact_text(&events), "World", "events: {events:?}");
        assert_final(&events, "canceled");
    }

    /// Yields one delta and panics, after the cancel if `after_cancel` is `true`.
    struct PanicAgent {
        after_cancel: bool,
    }

    #[async_trait]
    impl Agent<()> for PanicAgent {
        fn name(&self) -> &str {
            "panic"
        }
        fn description(&self) -> &str {
            "test-only agent that panics"
        }
        async fn run(
            &self,
            ctx: RunContext<()>,
            _input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            let token = ctx.cancel().clone();
            let after_cancel = self.after_cancel;
            let panics = stream::once(async move {
                if after_cancel {
                    token.cancelled().await;
                }
                panic!("test panic in the driver")
            });
            Ok(stream::iter([delta("Wor")]).chain(panics).boxed())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_driver_that_panics_leaves_no_entry_and_no_wait() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        seed(store.as_ref(), "live", crate::TaskState::Working).await;
        let s = AgentCoreServer::builder()
            .agent(Arc::new(PanicAgent { after_cancel: true }))
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");
        let body = stream_live(&s).await;
        first_artifact_frame(store.as_ref()).await;
        let start = tokio::time::Instant::now();
        cancel_live(&s).await;

        let body = tokio::time::timeout(BOUND, body).await.unwrap().unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
        let events = frame_results(&body, serde_json::json!(1));
        assert_eq!(artifact_text(&events), "Wor", "events: {events:?}");
        assert_final(&events, "canceled");
        assert!(
            s.state_for_a2a().cancels.ended("live").is_none(),
            "the entry of the run is gone"
        );
    }

    /// A server for `agent` with `store`.
    fn server_on(
        agent: Arc<dyn Agent<()>>,
        store: Arc<dyn crate::TaskStore>,
    ) -> AgentCoreServer<()> {
        AgentCoreServer::builder()
            .agent(agent)
            .with_default_context()
            .task_store(store)
            .build()
            .expect("server builds")
    }

    const SEND_LIVE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"message/send",
        "params":{"message":{"role":"user","parts":[{"kind":"text","text":"first"}],
        "messageId":"m","taskId":"live"}}}"#;

    #[tokio::test(start_paused = true)]
    async fn a_run_that_panics_ends_its_task_as_failed() {
        for state in [crate::TaskState::Working, crate::TaskState::InputRequired] {
            let store = Arc::new(crate::InMemoryTaskStore::new(8));
            seed(store.as_ref(), "live", state).await;
            let s = server_on(
                Arc::new(PanicAgent {
                    after_cancel: false,
                }),
                store,
            );

            let body = tokio::time::timeout(BOUND, stream_live(&s).await)
                .await
                .expect("the stream ends")
                .unwrap();
            let events = frame_results(&body, serde_json::json!(1));
            assert_eq!(artifact_text(&events), "Wor", "events: {events:?}");
            assert_final(&events, "failed");

            let got = post_rpc(
                &s,
                r#"{"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{"id":"live"}}"#,
            )
            .await;
            assert_eq!(
                got["result"]["status"]["state"], "failed",
                "{state:?}: {got}"
            );
            assert!(s.state_for_a2a().cancels.ended("live").is_none());
        }
    }

    /// The cancel wins the state. The frame of the panic reports it. The slow store
    /// shows that the stream gets the frame that comes after the cancel.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panic_after_a_cancel_reports_canceled_to_a_slow_stream() {
        let (s, store) = slow_server(Arc::new(PanicAgent { after_cancel: true })).await;
        let body = stream_live(&s).await;
        first_artifact_frame(store.as_ref()).await;
        cancel_live(&s).await;

        let body = tokio::time::timeout(BOUND, body).await.unwrap().unwrap();
        assert_final(&frame_results(&body, serde_json::json!(1)), "canceled");
    }

    /// A store with a fault: one of its methods panics.
    struct PanicStore {
        inner: crate::InMemoryTaskStore,
        /// The first `update_state` panics.
        first_update_panics: std::sync::atomic::AtomicBool,
        /// Each `append_event` panics.
        appends_panic: bool,
    }

    #[async_trait]
    impl crate::TaskStore for PanicStore {
        async fn create(&self, task: crate::Task) -> Result<(), crate::AgentCoreError> {
            self.inner.create(task).await
        }
        async fn get(&self, id: &str) -> Result<Option<crate::Task>, crate::AgentCoreError> {
            self.inner.get(id).await
        }
        async fn update_state(
            &self,
            id: &str,
            expected: crate::TaskState,
            next: crate::TaskState,
        ) -> Result<bool, crate::AgentCoreError> {
            let panics = self
                .first_update_panics
                .swap(false, std::sync::atomic::Ordering::SeqCst);
            assert!(!panics, "test panic in update_state");
            self.inner.update_state(id, expected, next).await
        }
        async fn set_artifacts(
            &self,
            id: &str,
            artifacts: Vec<crate::Artifact>,
        ) -> Result<(), crate::AgentCoreError> {
            self.inner.set_artifacts(id, artifacts).await
        }
        async fn append_event(
            &self,
            id: &str,
            event: crate::TaskEvent,
        ) -> Result<u64, crate::AgentCoreError> {
            assert!(!self.appends_panic, "test panic in append_event");
            self.inner.append_event(id, event).await
        }
        async fn subscribe(
            &self,
            id: &str,
            from: u64,
        ) -> Result<BoxStream<'static, crate::TaskEvent>, crate::AgentCoreError> {
            self.inner.subscribe(id, from).await
        }
    }

    /// Run `message/send` on a task in `state` and check that it answers with `failed`.
    async fn assert_send_fails_the_task(store: PanicStore, state: crate::TaskState) {
        let store = Arc::new(store);
        seed(store.as_ref(), "live", state).await;
        let s = server_on(Arc::new(EchoAgent), store);

        let v = tokio::time::timeout(BOUND, post_rpc(&s, SEND_LIVE))
            .await
            .expect("the request ends");
        assert_eq!(v["result"]["status"]["state"], "failed", "{v}");
        assert!(s.state_for_a2a().cancels.ended("live").is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_panic_before_the_task_is_working_fails_the_task() {
        let store = PanicStore {
            inner: crate::InMemoryTaskStore::new(8),
            first_update_panics: true.into(),
            appends_panic: false,
        };
        assert_send_fails_the_task(store, crate::TaskState::Submitted).await;
    }

    /// The end of the failed task uses the store again, and the store panics again.
    /// The request must still end.
    #[tokio::test(start_paused = true)]
    async fn a_store_that_always_panics_does_not_hang_the_request() {
        let store = PanicStore {
            inner: crate::InMemoryTaskStore::new(8),
            first_update_panics: false.into(),
            appends_panic: true,
        };
        assert_send_fails_the_task(store, crate::TaskState::Working).await;
    }

    /// The text of the new user message.
    fn last_user_text(input: &AgentInput) -> String {
        match input.messages.last() {
            Some(Item::UserMessage { content }) => match content.first() {
                Some(ContentPart::Text { text }) => text.clone(),
                other => panic!("unexpected content: {other:?}"),
            },
            other => panic!("unexpected input: {other:?}"),
        }
    }

    /// Yields the input as a delta. The run `first` then waits for `release`. Each
    /// other run waits for its cancel.
    struct TwoRunAgent {
        release: paigasus_helikon_core::CancellationToken,
    }

    #[async_trait]
    impl Agent<()> for TwoRunAgent {
        fn name(&self) -> &str {
            "two-run"
        }
        fn description(&self) -> &str {
            "test-only agent for two runs on one task"
        }
        async fn run(
            &self,
            ctx: RunContext<()>,
            input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            let text = last_user_text(&input);
            let end = if text == "first" {
                self.release.clone()
            } else {
                ctx.cancel().clone()
            };
            let waits =
                stream::once(async move { end.cancelled().await }).filter_map(|()| async { None });
            Ok(stream::iter([delta(&text)]).chain(waits).boxed())
        }
    }

    /// An `input-required` task keeps its state at the end of a run. So the second
    /// run can still be cancelled after the first one ended.
    #[tokio::test]
    async fn the_end_of_a_first_run_keeps_the_second_run_cancellable() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        seed(store.as_ref(), "live", crate::TaskState::InputRequired).await;
        let release = paigasus_helikon_core::CancellationToken::new();
        let agent = TwoRunAgent {
            release: release.clone(),
        };
        let s = Arc::new(server_on(
            Arc::new(agent),
            Arc::clone(&store) as Arc<dyn crate::TaskStore>,
        ));

        let first = tokio::spawn({
            let s = Arc::clone(&s);
            async move { post_rpc(&s, SEND_LIVE).await }
        });
        first_artifact_frame(store.as_ref()).await;
        // The second run is registered when this returns.
        let second = stream_live(&s).await;
        release.cancel();
        // `message/send` answers after the driver of the first run ended.
        tokio::time::timeout(BOUND, first).await.unwrap().unwrap();

        cancel_live(&s).await;
        let body = tokio::time::timeout(BOUND, second).await.unwrap().unwrap();
        assert_final(&frame_results(&body, serde_json::json!(1)), "canceled");
    }

    /// Yields the input as a delta. The run `first` panics after `first_panics`. Each
    /// other run waits for `second_ends`, or for its cancel if that is `None`. Then it
    /// ends, or panics if `second_panics` is `true`.
    #[derive(Clone, Default)]
    struct PanicFirstAgent {
        first_panics: paigasus_helikon_core::CancellationToken,
        second_ends: Option<paigasus_helikon_core::CancellationToken>,
        second_panics: bool,
    }

    #[async_trait]
    impl Agent<()> for PanicFirstAgent {
        fn name(&self) -> &str {
            "panic-first"
        }
        fn description(&self) -> &str {
            "test-only agent for a panic of the older run"
        }
        async fn run(
            &self,
            ctx: RunContext<()>,
            input: AgentInput,
        ) -> Result<BoxStream<'static, AgentEvent>, AgentError> {
            let text = last_user_text(&input);
            let (end, panics) = if text == "first" {
                (self.first_panics.clone(), true)
            } else {
                let end = self.second_ends.clone();
                (
                    end.unwrap_or_else(|| ctx.cancel().clone()),
                    self.second_panics,
                )
            };
            let ends = stream::once(async move {
                end.cancelled().await;
                assert!(!panics, "test panic in the driver");
            })
            .filter_map(|()| async { None });
            Ok(stream::iter([delta(&text)]).chain(ends).boxed())
        }
    }

    /// Start a run `first` on a task in `state` with `message/send`. Return when the
    /// agent of that run is active.
    async fn start_first_run(
        agent: PanicFirstAgent,
        state: crate::TaskState,
    ) -> (
        Arc<AgentCoreServer<()>>,
        tokio::task::JoinHandle<serde_json::Value>,
    ) {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        seed(store.as_ref(), "live", state).await;
        let s = Arc::new(server_on(
            Arc::new(agent),
            Arc::clone(&store) as Arc<dyn crate::TaskStore>,
        ));
        let first = tokio::spawn({
            let s = Arc::clone(&s);
            async move { post_rpc(&s, SEND_LIVE).await }
        });
        first_artifact_frame(store.as_ref()).await;
        (s, first)
    }

    /// Wait for the answer of `message/send`. It comes after the driver ended.
    async fn ended_run(run: tokio::task::JoinHandle<serde_json::Value>) -> serde_json::Value {
        tokio::time::timeout(BOUND, run).await.unwrap().unwrap()
    }

    async fn get_live(server: &AgentCoreServer<()>) -> serde_json::Value {
        post_rpc(
            server,
            r#"{"jsonrpc":"2.0","id":4,"method":"tasks/get","params":{"id":"live"}}"#,
        )
        .await
    }

    /// Check that the log has one final frame, the last event, with `state`.
    fn assert_one_final(events: &[serde_json::Value], state: &str) {
        let finals = events.iter().filter(|e| e["final"] == true).count();
        assert_eq!(finals, 1, "events: {events:?}");
        assert_final(events, state);
    }

    #[tokio::test]
    async fn a_panic_of_an_older_run_leaves_the_task_to_the_newer_run() {
        let states = [
            (crate::TaskState::Working, "working"),
            (crate::TaskState::InputRequired, "input-required"),
        ];
        for (state, name) in states {
            let agent = PanicFirstAgent::default();
            let first_panics = agent.first_panics.clone();
            let (s, first) = start_first_run(agent, state).await;
            // The second run is registered when this returns.
            let second = stream_live(&s).await;
            first_panics.cancel();
            let answer = ended_run(first).await;
            assert_eq!(answer["result"]["status"]["state"], name, "{answer}");

            cancel_live(&s).await;
            let body = tokio::time::timeout(BOUND, second).await.unwrap().unwrap();
            assert_one_final(&frame_results(&body, serde_json::json!(1)), "canceled");
        }
    }

    #[tokio::test]
    async fn a_newer_run_completes_its_task_after_a_panic_of_the_older_run() {
        let second_ends = paigasus_helikon_core::CancellationToken::new();
        let agent = PanicFirstAgent {
            second_ends: Some(second_ends.clone()),
            ..PanicFirstAgent::default()
        };
        let first_panics = agent.first_panics.clone();
        let (s, first) = start_first_run(agent, crate::TaskState::Working).await;
        let second = stream_live(&s).await;
        first_panics.cancel();
        ended_run(first).await;

        second_ends.cancel();
        let body = tokio::time::timeout(BOUND, second).await.unwrap().unwrap();
        assert_one_final(&frame_results(&body, serde_json::json!(1)), "completed");
        let got = get_live(&s).await;
        assert_eq!(got["result"]["status"]["state"], "completed", "{got}");
        assert_eq!(got["result"]["artifacts"][0]["parts"][0]["text"], "hi");
    }

    #[tokio::test]
    async fn a_panic_of_the_newer_run_fails_the_task_after_an_older_panic() {
        let second_ends = paigasus_helikon_core::CancellationToken::new();
        let agent = PanicFirstAgent {
            second_ends: Some(second_ends.clone()),
            second_panics: true,
            ..PanicFirstAgent::default()
        };
        let first_panics = agent.first_panics.clone();
        let (s, first) = start_first_run(agent, crate::TaskState::Working).await;
        let second = stream_live(&s).await;
        first_panics.cancel();
        ended_run(first).await;

        second_ends.cancel();
        let body = tokio::time::timeout(BOUND, second).await.unwrap().unwrap();
        assert_one_final(&frame_results(&body, serde_json::json!(1)), "failed");
        let got = get_live(&s).await;
        assert_eq!(got["result"]["status"]["state"], "failed", "{got}");
    }

    /// The newer run has ended, so there is no entry. An `input-required` task keeps
    /// its state at the end of that run, and the older run must still end it.
    #[tokio::test]
    async fn a_panic_of_an_older_run_fails_the_task_when_the_newer_run_ended() {
        let second_ends = paigasus_helikon_core::CancellationToken::new();
        second_ends.cancel();
        let agent = PanicFirstAgent {
            second_ends: Some(second_ends),
            ..PanicFirstAgent::default()
        };
        let first_panics = agent.first_panics.clone();
        let (s, first) = start_first_run(agent, crate::TaskState::InputRequired).await;
        let second = tokio::spawn({
            let s = Arc::clone(&s);
            async move {
                let body = SEND_LIVE.replace("first", "second");
                post_rpc(&s, &body).await
            }
        });
        ended_run(second).await;
        assert!(s.state_for_a2a().cancels.ended("live").is_none());

        first_panics.cancel();
        let answer = ended_run(first).await;
        assert_eq!(answer["result"]["status"]["state"], "failed", "{answer}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_hanging_driver_does_not_hold_the_stream() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        seed(store.as_ref(), "live", crate::TaskState::Working).await;
        let s = AgentCoreServer::builder()
            .agent(Arc::new(EchoAgent))
            .runner(Arc::new(HangingRunner))
            .with_default_context()
            .task_store(Arc::clone(&store) as Arc<dyn crate::TaskStore>)
            .build()
            .expect("server builds");
        let body = stream_live(&s).await;
        first_artifact_frame(store.as_ref()).await;
        let start = tokio::time::Instant::now();
        cancel_live(&s).await;

        let body = tokio::time::timeout(BOUND, body).await.unwrap().unwrap();
        let waited = start.elapsed();
        assert!(
            waited >= Duration::from_secs(10) && waited < Duration::from_secs(11),
            "waited {waited:?}"
        );
        let events = frame_results(&body, serde_json::json!(1));
        assert_eq!(artifact_text(&events), "Wor", "events: {events:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_with_the_final_frame_does_not_wait_for_the_driver() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        seed(store.as_ref(), "old", crate::TaskState::Completed).await;
        store
            .append_event(
                "old",
                crate::TaskEvent {
                    seq: 0,
                    payload: super::status_update("old", "ctx", crate::TaskState::Completed, true),
                },
            )
            .await
            .unwrap();
        let s = AgentCoreServer::builder()
            .agent(Arc::new(EchoAgent))
            .with_default_context()
            .task_store(store)
            .build()
            .expect("server builds");
        // The driver has written its final frame and has not removed its entry yet.
        s.state_for_a2a().cancels.register(
            "old".to_owned(),
            paigasus_helikon_core::CancellationToken::new(),
        );

        let start = tokio::time::Instant::now();
        let body = post_sse(
            &s,
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/resubscribe","params":{"id":"old"}}"#,
        )
        .await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(frame_results(&body, serde_json::json!(1)).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_finished_task_with_no_driver_ends_at_once() {
        let store = Arc::new(crate::InMemoryTaskStore::new(8));
        seed(store.as_ref(), "old", crate::TaskState::Completed).await;
        store
            .append_event(
                "old",
                crate::TaskEvent {
                    seq: 0,
                    payload: serde_json::json!({"kind": "status-update", "final": false}),
                },
            )
            .await
            .unwrap();
        let s = AgentCoreServer::builder()
            .agent(Arc::new(EchoAgent))
            .with_default_context()
            .task_store(store)
            .build()
            .expect("server builds");

        let start = tokio::time::Instant::now();
        let body = post_sse(
            &s,
            r#"{"jsonrpc":"2.0","id":1,"method":"tasks/resubscribe","params":{"id":"old"}}"#,
        )
        .await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(frame_results(&body, serde_json::json!(1)).len(), 1);
    }
}
