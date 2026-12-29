//! Interrupts: a tool call that waits for an approval ends the run, and a later run
//! with `resume` continues it.
//!
//! # The path of an approval
//!
//! 1. A tool call needs an approval. Core defers it, and the run ends with
//!    [`AgentEvent::RunDeferred`](paigasus_helikon_core::AgentEvent::RunDeferred).
//! 2. [`AgUiInterrupts::save`] puts the session log of the run into the
//!    [`InterruptStore`]. Only then the client gets `RUN_FINISHED` with the interrupts.
//! 3. A request with `resume` comes. [`AgUiInterrupts::check`] compares it with the
//!    stored run. A refusal changes nothing, so a correct answer can follow.
//! 4. [`AgUiInterrupts::claim`] removes the stored run. Of two requests at the same
//!    time, only one gets it, and only that one starts a run. A small record without the
//!    conversation stays, so that a repeated answer gets an error that says so.
//!
//! # What the client cannot change
//!
//! The tool, the arguments and the conversation of a resumed run come from the store.
//! The client gives only one decision for each interrupt.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use async_trait::async_trait;
use axum::http::StatusCode;
use jiff::{SignedDuration, Timestamp};
use paigasus_helikon_core::{
    open_deferrals, ApprovalHandler, ApprovalOutcome, PendingToolCall, RunContext, Session,
    SessionEvent, ToolResolution,
};
use paigasus_helikon_runtime_axum::SessionKey;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    agui::{
        map::EventMapper,
        types::{event, Payload, Refusal, ResumeEntry, ResumeStatus},
    },
    error::AgentCoreError,
};

/// The keep time of an interrupt when the developer sets none.
const DEFAULT_KEEP_TIME: Duration = Duration::from_secs(24 * 60 * 60);

/// The largest stored run when the developer sets no limit: two times the largest
/// request body.
const DEFAULT_MAX_RUN_BYTES: usize = 4 * 1024 * 1024;

/// The number of interrupted runs that [`AgUiInterrupts::in_memory`] keeps.
const DEFAULT_MAX_RUNS: usize = 1024;

/// The size of all runs that an [`InMemoryInterruptStore`] keeps by default.
const DEFAULT_MAX_BYTES: usize = 64 * 1024 * 1024;

/// How many answered interrupt ids a thread remembers.
const MAX_ANSWERED: usize = 64;

/// How long an accepted answer waits for the store to keep its record.
const RECORD_TIMEOUT: Duration = Duration::from_secs(2);

/// The error codes. The Strands adapter for AG-UI uses the same texts, except for
/// `EXPIRED`, `ANSWERED` and `NOT_OPEN`, which it does not have.
mod code {
    pub(super) const PENDING: &str = "PENDING_INTERRUPTS";
    pub(super) const UNKNOWN: &str = "UNKNOWN_INTERRUPT_ID";
    pub(super) const ANSWERED: &str = "INTERRUPT_ALREADY_ANSWERED";
    pub(super) const NOT_OPEN: &str = "INTERRUPT_NOT_OPEN";
    pub(super) const PARTIAL: &str = "PARTIAL_RESUME";
    pub(super) const PAYLOAD: &str = "INVALID_PAYLOAD";
    pub(super) const EXPIRED: &str = "INTERRUPT_EXPIRED";
    pub(super) const RESUME: &str = "INTERRUPT_RESUME_ERROR";
}

/// Turns on interrupts for AG-UI: a tool call that needs an approval ends the run, and
/// the client continues it with `resume`.
///
/// Give it to
/// [`AgentCoreServerBuilder::agui_interrupts`](crate::AgentCoreServerBuilder::agui_interrupts).
/// Without it, a call that needs an approval is denied.
///
/// A call needs an approval when the permission policy gives `AskUser` or `Defer`, or
/// when a guard rule asks. This includes the guards that are on by default. If the
/// [`ContextProvider`](paigasus_helikon_runtime_axum::ContextProvider) sets an
/// `ApprovalHandler`, that handler decides, and only its `Defer` gives an interrupt.
///
/// # Who can approve
///
/// **Each client that can call the route can approve the calls of its own threads.** Use
/// interrupts only if that is correct for your tools, or if a gateway in front of the
/// agent controls the approvals.
///
/// - If your `AuthLayer` puts a [`Principal`](paigasus_helikon_runtime_axum::Principal)
///   into the request, an interrupt belongs to that principal, and a different one cannot
///   answer it.
/// - **With no `Principal`, nobody owns a thread.** Each caller that knows the thread id
///   and the interrupt id can approve the call. The interrupt id is random, and it is
///   then the only secret. The server logs one warning about this.
/// - **A bearer value that many people share is one caller.** An `AuthLayer` that checks
///   only such a value cannot tell them apart, so it sets no `Principal`. The program in
///   front of the agent must then check who can approve.
///
/// # Durable storage
///
/// **An approval by a person needs a durable store.** [`AgUiInterrupts::in_memory`] loses
/// each open interrupt when the process stops, and two replicas do not share it. A lost
/// interrupt never runs the tool: the answer gets the error `UNKNOWN_INTERRUPT_ID`. For
/// production, implement [`InterruptStore`] over a database.
#[derive(Clone)]
pub struct AgUiInterrupts {
    store: Arc<dyn InterruptStore>,
    keep_time: Duration,
    max_run_bytes: usize,
    warned: Arc<AtomicBool>,
}

impl AgUiInterrupts {
    /// Keep interrupted runs in `store`.
    ///
    /// Do not share one store between different agents. Give each agent a table or a
    /// prefix of its own.
    pub fn new(store: Arc<dyn InterruptStore>) -> Self {
        Self {
            store,
            keep_time: DEFAULT_KEEP_TIME,
            max_run_bytes: DEFAULT_MAX_RUN_BYTES,
            warned: Arc::default(),
        }
    }

    /// Keep up to 1024 interrupted runs in the memory of this process, for tests and
    /// development. See [`InMemoryInterruptStore`].
    pub fn in_memory() -> Self {
        Self::new(Arc::new(InMemoryInterruptStore::new(DEFAULT_MAX_RUNS)))
    }

    /// Set how long an interrupt can be approved. The default is 24 hours.
    ///
    /// The client gets the end of this time as `expiresAt`. After it, an approval is
    /// refused. A denial still works while the store has the run. A request with no
    /// `resume` then drops the interrupt and starts a normal run.
    pub fn keep_time(mut self, keep_time: Duration) -> Self {
        self.keep_time = keep_time;
        self
    }

    /// Set the largest size of one stored run, as JSON text. The default is 4 MiB.
    ///
    /// A run holds its whole conversation. A run that is larger ends with an error, and
    /// the tool calls that wait for an approval do not run. Tools that needed no approval
    /// can have run before, and a new run can repeat their effects.
    pub fn max_run_bytes(mut self, max_run_bytes: usize) -> Self {
        self.max_run_bytes = max_run_bytes;
        self
    }

    /// The thread of a request. Logs one warning if the caller has no principal.
    pub(crate) fn thread(&self, principal: Option<&str>, thread_id: &str) -> Thread {
        if principal.is_none() && !self.warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                target: "paigasus::runtime_agentcore::agui",
                ?thread_id,
                "AG-UI interrupts are on, and a request has no `Principal`: each caller that \
                 knows the thread id and the interrupt id can approve its tool calls. This \
                 warning comes one time"
            );
        }
        Thread {
            key: SessionKey::new(principal, Some(thread_id))
                .storage_key()
                .expect("a key with a thread id"),
            principal: principal.map(str::to_owned),
            id: thread_id.to_owned(),
            answered: Vec::new(),
        }
    }

    /// Let a call that needs an approval end the run.
    pub(crate) fn enable<Ctx: Send + Sync + 'static>(ctx: RunContext<Ctx>) -> RunContext<Ctx> {
        let ctx = if ctx.approval_handler().is_none() {
            ctx.with_approval_handler(Arc::new(AskClient))
        } else {
            ctx
        };
        ctx.with_deferred_tool_calls(true)
    }

    /// Compare a request with the open interrupts of its thread.
    pub(crate) async fn check(
        &self,
        thread: &mut Thread,
        resume: &[ResumeEntry],
    ) -> Result<Checked, Refusal> {
        let mut stored = self.store.get(&thread.key).await.map_err(store_failed)?;
        // The run says to which thread it belongs, so a store that compares keys in a
        // different way cannot give the run of a different caller.
        if stored.as_ref().is_some_and(|run| run.key != thread.key) {
            tracing::error!(
                target: "paigasus::runtime_agentcore::agui",
                "the interrupt store found the run of a different key; the run is ignored. \
                 The store must compare keys byte for byte"
            );
            stored = None;
        }
        if let Some(run) = &stored {
            thread.answered.clone_from(&run.answered);
        }
        let now = Timestamp::now();
        let Some(run) = stored.filter(|run| !run.interrupts.is_empty()) else {
            if resume.iter().all(|e| e.status == ResumeStatus::Cancelled) {
                if !resume.is_empty() {
                    tracing::warn!(
                        target: "paigasus::runtime_agentcore::agui",
                        thread_id = ?thread.id,
                        "the request cancels interrupts that are not open; the cancellation \
                         is ignored and a normal run starts"
                    );
                }
                return Ok(Checked::Run);
            }
            return Err(thread.not_open(resume.iter().map(|e| e.interrupt_id.as_str())));
        };
        if !resume.is_empty() {
            let resolutions = run.resolutions(thread, resume, now)?;
            return Ok(Checked::Resume(Box::new(Resume { run, resolutions })));
        }
        if run.expired(now) {
            // The tool does not run. If a different request was faster, its run is the
            // owner of the interrupt, and this one continues nothing either.
            let claimed = self.store.claim(&thread.key, &run.id).await;
            claimed.map_err(store_failed)?;
            return Ok(Checked::Run);
        }
        if thread.principal.is_some() {
            tracing::info!(
                target: "paigasus::runtime_agentcore::agui",
                thread_id = ?thread.id,
                "the thread has open interrupts; the client gets them again and no model runs"
            );
            let frames = run.interrupts.into_iter().map(|i| i.frame).collect();
            return Ok(Checked::StillOpen(frames));
        }
        // Without a principal, the id is the only secret of the person who can approve.
        Err(Refusal::with_code(
            StatusCode::CONFLICT,
            code::PENDING,
            "the thread has open interrupts: send `resume` with an answer for each",
        ))
    }

    /// Take the stored run, so that no other request can continue it.
    pub(crate) async fn claim(&self, thread: &Thread, resume: &Resume) -> Result<(), Refusal> {
        // Again, because the context provider can need time after `check`.
        let approves = resume
            .resolutions
            .iter()
            .any(|(_, r)| matches!(r, ToolResolution::Approved));
        if approves && resume.run.expired(Timestamp::now()) {
            return Err(expired());
        }
        match self.store.claim(&thread.key, &resume.run.id).await {
            Ok(true) => {}
            Ok(false) => return Err(gone()),
            Err(e) => return Err(store_failed(e)),
        }
        for (interrupt, (_, resolution)) in resume.run.interrupts.iter().zip(&resume.resolutions) {
            tracing::info!(
                target: "paigasus::runtime_agentcore::agui",
                principal = ?thread.principal,
                thread_id = ?thread.id,
                interrupt_id = %interrupt.id,
                tool = ?interrupt.tool,
                approved = matches!(resolution, ToolResolution::Approved),
                "a tool call was decided"
            );
        }
        // Only for a better error text. Without the record, a repeated answer is unknown.
        // So the run does not wait long for it. If the store writes the record later, it
        // cannot replace a new open interrupt: see `InterruptStore::insert`.
        let now = Timestamp::now();
        let record = InterruptedRun {
            expires_at: now,
            delete_after: after(now, self.keep_time),
            answered: thread.answered_with(&resume.run),
            interrupts: Vec::new(),
            used_tool_call_ids: HashSet::new(),
            events: Vec::new(),
            ..InterruptedRun::empty(thread)
        };
        let insert = self.store.insert(&thread.key, record);
        let error = match tokio::time::timeout(RECORD_TIMEOUT, insert).await {
            Ok(Ok(_)) => return Ok(()),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "the store did not answer in time".to_owned(),
        };
        tracing::warn!(
            target: "paigasus::runtime_agentcore::agui",
            %error,
            "the record of an answered interrupt was not stored"
        );
        Ok(())
    }

    /// Store a run that ended with deferred `calls`, and return the last frames of its
    /// stream. If the run cannot be stored, they are an error and not an interrupt.
    pub(crate) async fn save(
        &self,
        thread: &Thread,
        session: &dyn Session,
        calls: &[PendingToolCall],
        mapper: &mut EventMapper,
    ) -> Vec<Value> {
        match self.try_save(thread, session, calls, mapper).await {
            Ok(interrupts) => mapper.interrupted(interrupts),
            Err((code, message)) => mapper.failed(code, message),
        }
    }

    async fn try_save(
        &self,
        thread: &Thread,
        session: &dyn Session,
        calls: &[PendingToolCall],
        mapper: &EventMapper,
    ) -> Result<Vec<Value>, (&'static str, &'static str)> {
        // `SessionError` and `AgentCoreError` can name internal details.
        let internal = |error: &dyn fmt::Display| {
            tracing::error!(
                target: "paigasus::runtime_agentcore::agui",
                %error,
                "an interrupted run was not stored; its tool calls do not run"
            );
            (code::RESUME, "the server could not store the interrupt")
        };
        let events = session.events(None).await.map_err(|e| internal(&e))?;
        // The resume needs the raw calls of the log. A runner that does not write them
        // cannot continue the run.
        let raw: HashMap<String, PendingToolCall> = open_deferrals(&events)
            .into_iter()
            .map(|c| (c.deferral_id().to_owned(), c))
            .collect();
        let ids: HashSet<&str> = calls.iter().map(PendingToolCall::deferral_id).collect();
        if ids.is_empty() || ids.len() != raw.len() || !ids.iter().all(|id| raw.contains_key(*id)) {
            return Err(internal(&"the runner did not record the deferred calls"));
        }
        let expires_at = after(Timestamp::now(), self.keep_time);
        let shown_expiry = expires_at.to_string();
        let interrupts: Vec<OpenInterrupt> = calls
            .iter()
            .map(|call| {
                let raw = &raw[call.deferral_id()];
                let redacted = raw.args() != call.args() || raw.prompt() != call.prompt();
                let tool_call_id = mapper.agui_id_of(call.call_id());
                OpenInterrupt {
                    id: call.deferral_id().to_owned(),
                    call_id: call.call_id().to_owned(),
                    tool: call.tool().to_owned(),
                    frame: event::tool_approval(call, &tool_call_id, redacted, &shown_expiry),
                    tool_call_id,
                }
            })
            .collect();
        let frames = interrupts.iter().map(|i| i.frame.clone()).collect();
        let run = InterruptedRun {
            expires_at,
            // So that a late denial still finds the run.
            delete_after: after(expires_at, self.keep_time),
            interrupts,
            used_tool_call_ids: mapper.used_ids().clone(),
            events,
            answered: thread.answered.clone(),
            ..InterruptedRun::empty(thread)
        };
        let size = serde_json::to_vec(&run).map_err(|e| internal(&e))?.len();
        if size > self.max_run_bytes {
            tracing::error!(
                target: "paigasus::runtime_agentcore::agui",
                size,
                max_run_bytes = self.max_run_bytes,
                "an interrupted run is too large to store; its tool calls do not run"
            );
            return Err((
                code::RESUME,
                "the conversation is too large to wait for an approval",
            ));
        }
        match self.store.insert(&thread.key, run).await {
            Ok(true) => Ok(frames),
            Ok(false) => Err((
                code::PENDING,
                "a different run of this thread already waits for an approval",
            )),
            Err(e) => Err(internal(&e)),
        }
    }
}

/// `time` plus `duration`, or the last possible time.
fn after(time: Timestamp, duration: Duration) -> Timestamp {
    SignedDuration::try_from(duration)
        .ok()
        .and_then(|d| time.checked_add(d).ok())
        .unwrap_or(Timestamp::MAX)
}

/// The thread of one request, with its caller.
#[derive(Clone)]
pub(crate) struct Thread {
    /// The key of the store. It holds the principal and the thread id.
    key: String,
    principal: Option<String>,
    id: String,
    /// The interrupts of the thread that have an answer.
    answered: Vec<String>,
}

impl Thread {
    /// The error for the first of `ids` that is not open.
    ///
    /// It says "answered" only to the caller of the thread, and only for an id that this
    /// caller knows. So it tells nobody that an interrupt exists.
    fn not_open<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> Refusal {
        if ids
            .into_iter()
            .any(|id| self.answered.iter().any(|a| a == id))
        {
            answered()
        } else {
            unknown()
        }
    }

    /// The answered ids of the thread after an answer for `run`.
    fn answered_with(&self, run: &InterruptedRun) -> Vec<String> {
        let mut ids = self.answered.clone();
        for interrupt in &run.interrupts {
            // The handler and `claim` both add the ids of the run.
            if !ids.contains(&interrupt.id) {
                ids.push(interrupt.id.clone());
            }
        }
        let old = ids.len().saturating_sub(MAX_ANSWERED);
        ids.split_off(old)
    }

    /// Remember that `run` has an answer, for an interrupt later in the same request.
    pub(crate) fn set_answered(&mut self, run: &InterruptedRun) {
        self.answered = self.answered_with(run);
    }
}

/// What a request does with the interrupts of its thread.
pub(crate) enum Checked {
    /// Nothing: a normal run starts.
    Run,
    /// The thread waits for answers, and its principal gets the same interrupts again.
    StillOpen(Vec<Value>),
    /// It answers all of them.
    Resume(Box<Resume>),
}

/// An answer for an interrupt that this thread does not have.
fn unknown() -> Refusal {
    Refusal::with_code(
        StatusCode::CONFLICT,
        code::UNKNOWN,
        "the thread has no such open interrupt: it does not exist, or the server lost it. \
         The tool did not run because of this request",
    )
}

/// An answer for an interrupt that has one.
fn answered() -> Refusal {
    Refusal::with_code(
        StatusCode::CONFLICT,
        code::ANSWERED,
        "the interrupt already has an answer, and this request changes nothing. The outcome \
         is not known here: after an approval, the tool ran, runs now, or stopped",
    )
}

/// The interrupt was open when the request came, and then a different request or the store
/// removed it. Only a caller that passed the check with the correct id gets this.
fn gone() -> Refusal {
    Refusal::with_code(
        StatusCode::CONFLICT,
        code::NOT_OPEN,
        "the interrupt is not open any more, and this request changes nothing. A different \
         answer was faster, or the server lost the interrupt. The outcome is not known here",
    )
}

/// An approval that came too late.
fn expired() -> Refusal {
    Refusal::with_code(
        StatusCode::CONFLICT,
        code::EXPIRED,
        "the time to approve this interrupt is over: deny it, or send a new message with \
         no `resume`",
    )
}

/// The store failed. The detail goes to the log.
fn store_failed(error: AgentCoreError) -> Refusal {
    tracing::error!(
        target: "paigasus::runtime_agentcore::agui",
        %error,
        "the interrupt store failed"
    );
    Refusal::with_code(
        StatusCode::INTERNAL_SERVER_ERROR,
        code::RESUME,
        "the interrupt store failed",
    )
}

/// Turns each question of a policy or a guard into an interrupt.
struct AskClient;

#[async_trait]
impl ApprovalHandler for AskClient {
    async fn decide(&self, _tool: &str, _prompt: &str, _args: &Value) -> ApprovalOutcome {
        ApprovalOutcome::Defer
    }
}

/// A checked resume: the stored run, and one decision for each of its interrupts.
pub(crate) struct Resume {
    pub(crate) run: InterruptedRun,
    /// Deferral id → decision.
    pub(crate) resolutions: Vec<(String, ToolResolution)>,
}

/// One tool call that waits for an approval.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct OpenInterrupt {
    /// The id for the client. It is the random deferral id of core, so a model that
    /// repeats a tool call id does not repeat this one.
    id: String,
    /// The tool call id of the model provider.
    pub(crate) call_id: String,
    /// The tool call id that the client knows.
    pub(crate) tool_call_id: String,
    tool: String,
    /// The interrupt as the client got it.
    frame: Value,
}

/// A run that waits for approvals: all that a later run needs to continue it.
///
/// A store serializes it with serde, and does not need to read it.
///
/// **It holds the raw conversation and the raw arguments of the tool calls**, also when
/// output redaction is on. Protect the store as you protect a session store.
#[derive(Clone, Serialize, Deserialize)]
pub struct InterruptedRun {
    id: String,
    key: String,
    principal: Option<String>,
    expires_at: Timestamp,
    delete_after: Timestamp,
    /// Earlier interrupts of the thread that have an answer.
    answered: Vec<String>,
    /// Empty in the record that stays after an answer.
    interrupts: Vec<OpenInterrupt>,
    used_tool_call_ids: HashSet<String>,
    events: Vec<SessionEvent>,
}

impl fmt::Debug for InterruptedRun {
    // The events hold raw tool arguments, so the output omits them.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InterruptedRun")
            .field("id", &self.id)
            .field("expires_at", &self.expires_at)
            .field("interrupts", &self.interrupts.len())
            .finish_non_exhaustive()
    }
}

impl InterruptedRun {
    /// An entry for `thread` with a new id and no content.
    fn empty(thread: &Thread) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            key: thread.key.clone(),
            principal: thread.principal.clone(),
            expires_at: Timestamp::MIN,
            delete_after: Timestamp::MIN,
            answered: Vec::new(),
            interrupts: Vec::new(),
            used_tool_call_ids: HashSet::new(),
            events: Vec::new(),
        }
    }

    /// The random id of this entry, for [`InterruptStore::claim`]. The client never
    /// sees it.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The principal of the request, if it had one. For a limit for each caller.
    pub fn principal(&self) -> Option<&str> {
        self.principal.as_deref()
    }

    /// The end of the time in which the calls can be approved. After an answer, the time
    /// of that answer.
    pub fn expires_at(&self) -> Timestamp {
        self.expires_at
    }

    /// The time from which a store can delete the entry. It is later than
    /// [`expires_at`](Self::expires_at), so that a late denial works and a repeated answer
    /// gets the correct error.
    pub fn delete_after(&self) -> Timestamp {
        self.delete_after
    }

    /// Whether the calls still wait for an approval. [`InterruptStore::insert`] must not
    /// replace such an entry.
    pub fn is_open(&self) -> bool {
        !self.interrupts.is_empty() && !self.expired(Timestamp::now())
    }

    fn expired(&self, now: Timestamp) -> bool {
        self.expires_at <= now
    }

    pub(crate) fn interrupts(&self) -> &[OpenInterrupt] {
        &self.interrupts
    }

    pub(crate) fn used_tool_call_ids(&self) -> &HashSet<String> {
        &self.used_tool_call_ids
    }

    pub(crate) fn events(&self) -> &[SessionEvent] {
        &self.events
    }

    /// One decision for each interrupt, or a refusal that changes nothing.
    fn resolutions(
        &self,
        thread: &Thread,
        entries: &[ResumeEntry],
        now: Timestamp,
    ) -> Result<Vec<(String, ToolResolution)>, Refusal> {
        let refuse = |code, message: String| {
            Refusal::with_code(StatusCode::UNPROCESSABLE_ENTITY, code, message)
        };
        let mut answers: HashMap<&str, &ResumeEntry> = HashMap::new();
        for entry in entries {
            let id = entry.interrupt_id.as_str();
            if !self.interrupts.iter().any(|i| i.id == id) {
                return Err(thread.not_open([id]));
            }
            if answers.insert(id, entry).is_some() {
                return Err(refuse(
                    code::RESUME,
                    format!("`resume` has two answers for the interrupt {id:?}"),
                ));
            }
        }
        if answers.len() != self.interrupts.len() {
            return Err(refuse(
                code::PARTIAL,
                format!(
                    "`resume` answers {} of {} open interrupts: send one answer for each",
                    answers.len(),
                    self.interrupts.len()
                ),
            ));
        }
        let mut resolutions = Vec::new();
        for interrupt in &self.interrupts {
            let approved = approved(answers[interrupt.id.as_str()]).ok_or_else(|| {
                refuse(
                    code::PAYLOAD,
                    format!(
                        "the answer for the interrupt {:?} must have the payload \
                         {{\"approved\": true}} or {{\"approved\": false}}, and no other field",
                        interrupt.id
                    ),
                )
            })?;
            if approved && self.expired(now) {
                return Err(expired());
            }
            let resolution = if approved {
                ToolResolution::Approved
            } else {
                ToolResolution::Denied {
                    reason: "the user did not approve this tool call".to_owned(),
                }
            };
            resolutions.push((interrupt.id.clone(), resolution));
        }
        Ok(resolutions)
    }
}

/// The decision of one entry. `None` for a payload that says something else.
///
/// The check is strict. A client that sends `editedArgs` with its approval believes that
/// the tool gets those arguments, and this server never changes them.
fn approved(entry: &ResumeEntry) -> Option<bool> {
    if entry.status == ResumeStatus::Cancelled {
        return Some(false);
    }
    match entry.payload? {
        Payload::Approved(approved) => Some(approved),
        Payload::Other => None,
    }
}

/// Keeps the runs that wait for an approval. One key has at most one entry.
///
/// The server makes the key from the thread id and, if there is one, the authenticated
/// principal. A key can hold any text that a client sends as its thread id.
///
/// # What an implementation must guarantee
///
/// An approved tool runs at most one time, and only its caller can approve it. The server
/// needs these three points from the store for that:
///
/// - **Keys are equal only if all bytes are equal.** Many databases compare text with no
///   case, ignore spaces at the end, or cut long text. Use a binary column or a binary
///   collation. If a key can be too long, use a hash of it, for example SHA-256.
/// - **[`claim`](InterruptStore::claim) is atomic** for all replicas. In SQL, one
///   `DELETE FROM … WHERE key = … AND id = …` with a check of the row count is sufficient.
///   A read and then a delete is not.
/// - **`claim` compares the `id`.** The thread can have a new entry since the server read
///   the old one. A `claim` that ignores the id removes the new entry, says `true` for the
///   old one, and the old tool call runs a second time.
///
/// [`assert_interrupt_store`] checks these points. Call it in a test of your store.
///
/// When a method fails, the server starts no run.
///
/// # Limits
///
/// [`AgUiInterrupts::max_run_bytes`] limits one entry. The store must limit the number of
/// entries. Use [`InterruptedRun::principal`] for a limit for each caller, so that one
/// caller cannot remove the approvals of others.
#[async_trait]
pub trait InterruptStore: Send + Sync {
    /// Store `run` if `key` has no entry, or one that is not
    /// [open](InterruptedRun::is_open). Returns `false`, and changes nothing, if `key` has
    /// an open entry.
    ///
    /// # Errors
    ///
    /// Returns [`AgentCoreError::Internal`] if the backing store fails.
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError>;

    /// The entry of `key`, also when it is not open. The store keeps it.
    ///
    /// A store can delete an entry after [`InterruptedRun::delete_after`].
    ///
    /// # Errors
    ///
    /// Returns [`AgentCoreError::Internal`] if the backing store fails.
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError>;

    /// Atomically remove the entry of `key` if its [`id`](InterruptedRun::id) is `id`.
    /// Returns `true` only to the one caller that removed it.
    ///
    /// # Errors
    ///
    /// Returns [`AgentCoreError::Internal`] if the backing store fails.
    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError>;
}

/// Check that `store` keeps the promises of [`InterruptStore`]. Call it in a test.
///
/// It uses new random keys, so the store can hold other entries. It leaves some small
/// entries in the store.
///
/// # Panics
///
/// Panics if the store breaks a promise or gives an error. The text names the promise.
pub async fn assert_interrupt_store(store: Arc<dyn InterruptStore>) {
    let entry = |key: &str, keep: Duration| {
        let now = Timestamp::now();
        let thread = Thread {
            key: key.to_owned(),
            principal: Some("conformance".to_owned()),
            id: key.to_owned(),
            answered: Vec::new(),
        };
        InterruptedRun {
            expires_at: after(now, keep),
            delete_after: after(now, DEFAULT_KEEP_TIME),
            interrupts: vec![OpenInterrupt {
                id: Uuid::new_v4().to_string(),
                call_id: "call".to_owned(),
                tool_call_id: "call".to_owned(),
                tool: "tool \u{1f9ea}".to_owned(),
                frame: serde_json::json!({"text": "\u{e9}\n\"'"}),
            }],
            ..InterruptedRun::empty(&thread)
        }
    };
    let open = Duration::from_secs(600);
    let key = format!("Conformance:{}:\u{e9}", Uuid::new_v4());

    assert!(
        store.get(&key).await.unwrap().is_none(),
        "a new key is empty"
    );
    let first = entry(&key, open);
    assert!(store.insert(&key, first.clone()).await.unwrap());
    let found = store
        .get(&key)
        .await
        .unwrap()
        .expect("`get` finds the entry");
    assert_eq!(
        serde_json::to_value(&found).unwrap(),
        serde_json::to_value(&first).unwrap(),
        "`get` gives the entry with no change"
    );
    assert!(
        !store.insert(&key, entry(&key, open)).await.unwrap(),
        "`insert` does not replace an open entry"
    );

    let padding = "x".repeat(600);
    let long = format!("{key}{padding}");
    assert!(store.insert(&long, entry(&long, open)).await.unwrap());
    for other in [
        key.to_lowercase(),
        key.to_uppercase(),
        format!("{key} "),
        format!(" {key}"),
        key.replace('\u{e9}', "e\u{301}"),
        key.replace('\u{e9}', "e"),
        format!("{long}y"),
    ] {
        assert!(
            store.get(&other).await.unwrap().is_none(),
            "keys are equal only if all bytes are equal: {other:?} found a different key"
        );
    }

    assert!(
        !store.claim(&key, "a different id").await.unwrap(),
        "`claim` compares the id"
    );
    let still = store.get(&key).await.unwrap();
    assert_eq!(
        still.as_ref().map(InterruptedRun::id),
        Some(first.id()),
        "a `claim` with a different id, or an `insert` that gives `false`, changes nothing"
    );
    let claims: Vec<_> = (0..16)
        .map(|_| {
            let (store, key, id) = (Arc::clone(&store), key.clone(), first.id.clone());
            tokio::spawn(async move { store.claim(&key, &id).await.unwrap() })
        })
        .collect();
    let mut won = 0;
    for claim in claims {
        won += usize::from(claim.await.unwrap());
    }
    assert_eq!(
        won, 1,
        "of claims at the same time, exactly one gets the entry"
    );
    assert!(
        store.get(&key).await.unwrap().is_none(),
        "`claim` removes the entry"
    );

    assert!(store
        .insert(&key, entry(&key, Duration::ZERO))
        .await
        .unwrap());
    let second = entry(&key, open);
    assert!(
        store.insert(&key, second.clone()).await.unwrap(),
        "`insert` replaces an entry that is not open"
    );
    assert!(
        !store.claim(&key, first.id()).await.unwrap(),
        "`claim` with the id of an old entry does not remove the new one"
    );
    assert!(store.claim(&key, second.id()).await.unwrap());
    assert!(store.claim(&long, "x").await.is_ok());
}

/// Keeps interrupted runs in the memory of one process.
///
/// It is for tests and development. A restart loses all open interrupts, and replicas do
/// not share them. An answer for a lost interrupt gets an error, and the tool does not
/// run.
///
/// # Limits
///
/// The store keeps each run as JSON text, so its size is close to the memory that it
/// needs. When a limit is reached, a new run replaces old ones:
///
/// - At the limit for one principal, the oldest run of that principal goes.
/// - At a limit of the store, entries with no open interrupt go first. Then the caller that
///   uses the most loses its oldest run. All requests with no principal count as one
///   caller here. If the caller of the new run uses the most and has no run in the store,
///   the store refuses the new run and removes nothing.
///
/// So one caller cannot remove the interrupts of a different caller that uses less. The
/// store cannot stop a person who has many principals.
#[derive(Debug)]
pub struct InMemoryInterruptStore {
    runs: Mutex<HashMap<String, Entry>>,
    max_runs: usize,
    max_runs_per_principal: usize,
    max_bytes: usize,
}

/// One run in memory.
struct Entry {
    json: String,
    id: String,
    principal: Option<String>,
    expires_at: Timestamp,
    delete_after: Timestamp,
    waits: bool,
}

impl fmt::Debug for Entry {
    // `json` holds raw tool arguments.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("id", &self.id)
            .field("bytes", &self.json.len())
            .finish_non_exhaustive()
    }
}

impl Entry {
    fn is_open(&self, now: Timestamp) -> bool {
        self.waits && self.expires_at > now
    }
}

impl InMemoryInterruptStore {
    /// Keep at most `max_runs` interrupted runs, a quarter of them for one principal, and
    /// at most 64 MiB. A value of 0 counts as 1.
    pub fn new(max_runs: usize) -> Self {
        let max_runs = max_runs.max(1);
        Self {
            runs: Mutex::default(),
            max_runs,
            max_runs_per_principal: (max_runs / 4).max(1),
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }

    /// Set how many runs one principal can have. A value of 0 counts as 1. It has no
    /// effect on requests with no principal, because the server cannot tell them apart.
    pub fn max_runs_per_principal(mut self, max_runs: usize) -> Self {
        self.max_runs_per_principal = max_runs.max(1);
        self
    }

    /// Set the size of all runs together, as JSON text. A run that is larger alone is not
    /// stored.
    pub fn max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.runs.lock().expect("interrupt store mutex poisoned")
    }

    /// The keys of the entries that must go before `new` can take the place of `key`.
    ///
    /// `None` if `new` cannot be stored: its caller would then use more than each other
    /// caller, and still take the place of an open run of one of them.
    fn victims(
        &self,
        runs: &HashMap<String, Entry>,
        key: &str,
        new: &Entry,
        now: Timestamp,
    ) -> Option<Vec<String>> {
        type Kept<'a> = HashMap<&'a str, &'a Entry>;
        fn oldest<'a>(kept: &Kept<'a>, choose: impl Fn(&Entry) -> bool) -> Option<&'a str> {
            kept.iter()
                .filter(|(_, e)| choose(e))
                .min_by_key(|(_, e)| e.expires_at)
                .map(|(key, _)| *key)
        }

        let mut kept: Kept<'_> = runs
            .iter()
            .filter(|(k, e)| *k != key && e.delete_after > now)
            .map(|(k, e)| (k.as_str(), e))
            .collect();
        while new.principal.is_some()
            && kept
                .values()
                .filter(|e| e.principal == new.principal)
                .count()
                >= self.max_runs_per_principal
        {
            let own = oldest(&kept, |e| e.principal == new.principal)?;
            kept.remove(own);
        }
        loop {
            let bytes: usize = kept.values().map(|e| e.json.len()).sum();
            let too_large = bytes + new.json.len() > self.max_bytes;
            if kept.len() < self.max_runs && !too_large {
                break;
            }
            if let Some(closed) = oldest(&kept, |e| !e.is_open(now)) {
                kept.remove(closed);
                continue;
            }
            let size = |e: &Entry| if too_large { e.json.len() } else { 1 };
            let mut used: HashMap<&Option<String>, usize> = HashMap::new();
            for e in kept.values() {
                *used.entry(&e.principal).or_default() += size(e);
            }
            // The new run counts for its caller, also if it is the first one.
            let own = used.get(&new.principal).copied().unwrap_or_default() + size(new);
            let first = !used.contains_key(&new.principal);
            if !first {
                used.insert(&new.principal, own);
            }
            let (largest, most) = used.into_iter().max_by_key(|(_, used)| *used)?;
            if first && own > most {
                return None;
            }
            let oldest = oldest(&kept, |e| e.principal == *largest)?;
            kept.remove(oldest);
        }
        let gone = runs.keys().filter(|k| !kept.contains_key(k.as_str()));
        Some(gone.cloned().collect())
    }
}

#[async_trait]
impl InterruptStore for InMemoryInterruptStore {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        let json =
            serde_json::to_string(&run).map_err(|e| AgentCoreError::Internal(e.to_string()))?;
        if json.len() > self.max_bytes {
            return Err(AgentCoreError::Internal(format!(
                "the run has {} bytes, and the store can keep {}",
                json.len(),
                self.max_bytes
            )));
        }
        let new = Entry {
            json,
            waits: !run.interrupts.is_empty(),
            id: run.id,
            principal: run.principal,
            expires_at: run.expires_at,
            delete_after: run.delete_after,
        };
        let now = Timestamp::now();
        let mut runs = self.lock();
        if runs.get(key).is_some_and(|old| old.is_open(now)) {
            return Ok(false);
        }
        let Some(victims) = self.victims(&runs, key, &new, now) else {
            return Err(AgentCoreError::Internal(
                "the interrupt store is full, and the caller of the new run uses the most".into(),
            ));
        };
        let lost = victims
            .iter()
            .filter_map(|key| runs.remove(key))
            .filter(|e| e.is_open(now))
            .count();
        if lost > 0 {
            tracing::warn!(
                target: "paigasus::runtime_agentcore::agui",
                lost,
                "the interrupt store is full; open interrupts are lost"
            );
        }
        runs.insert(key.to_owned(), new);
        Ok(true)
    }

    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        let json = self.lock().get(key).map(|e| e.json.clone());
        json.map(|json| serde_json::from_str(&json))
            .transpose()
            .map_err(|e| AgentCoreError::Internal(e.to_string()))
    }

    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError> {
        let mut runs = self.lock();
        let found = runs.get(key).is_some_and(|e| e.id == id);
        if found {
            runs.remove(key);
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn thread(principal: Option<&str>, id: &str) -> Thread {
        AgUiInterrupts::in_memory().thread(principal, id)
    }

    fn run(id: &str, expires_in_secs: i64) -> InterruptedRun {
        let now = Timestamp::now();
        InterruptedRun {
            id: id.to_owned(),
            expires_at: now + SignedDuration::from_secs(expires_in_secs),
            delete_after: now + SignedDuration::from_secs(600),
            interrupts: ["i1", "i2"]
                .map(|id| OpenInterrupt {
                    id: id.to_owned(),
                    call_id: format!("call-{id}"),
                    tool_call_id: format!("call-{id}"),
                    tool: "tool".to_owned(),
                    frame: json!({}),
                })
                .to_vec(),
            ..InterruptedRun::empty(&thread(None, "t"))
        }
    }

    fn run_of(principal: Option<&str>, id: &str, expires_in_secs: i64) -> InterruptedRun {
        InterruptedRun {
            principal: principal.map(str::to_owned),
            ..run(id, expires_in_secs)
        }
    }

    async fn has(store: &InMemoryInterruptStore, key: &str) -> bool {
        store.get(key).await.unwrap().is_some()
    }

    fn entries(value: Value) -> Vec<ResumeEntry> {
        serde_json::from_value(value).unwrap()
    }

    fn answer(id: &str, approved: bool) -> Value {
        json!({"interruptId": id, "status": "resolved", "payload": {"approved": approved}})
    }

    fn code_of(run: &InterruptedRun, resume: Value) -> &'static str {
        run.resolutions(&thread(None, "t"), &entries(resume), Timestamp::now())
            .unwrap_err()
            .code
            .unwrap()
    }

    #[tokio::test]
    async fn only_one_claim_gets_the_run() {
        let store = InMemoryInterruptStore::new(8);
        assert!(store.insert("k", run("a", 60)).await.unwrap());
        assert!(!store.insert("k", run("b", 60)).await.unwrap());
        assert!(!store.claim("k", "b").await.unwrap());
        assert!(!store.claim("other", "a").await.unwrap());
        assert!(store.claim("k", "a").await.unwrap());
        assert!(!store.claim("k", "a").await.unwrap());
        assert!(store.get("k").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_new_run_replaces_only_an_expired_one() {
        let store = InMemoryInterruptStore::new(8);
        assert!(store.insert("k", run("a", -1)).await.unwrap());
        assert!(store.insert("k", run("b", 60)).await.unwrap());
        assert_eq!(store.get("k").await.unwrap().unwrap().id(), "b");
    }

    #[tokio::test]
    async fn a_full_store_drops_the_run_that_expires_first() {
        let store = InMemoryInterruptStore::new(2);
        for (key, secs) in [("k1", 20), ("k2", 10), ("k3", 30)] {
            assert!(store.insert(key, run(key, secs)).await.unwrap());
        }
        assert!(store.get("k1").await.unwrap().is_some());
        assert!(store.get("k2").await.unwrap().is_none());
        assert!(store.get("k3").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn the_in_memory_store_keeps_the_promises() {
        assert_interrupt_store(Arc::new(InMemoryInterruptStore::new(64))).await;
    }

    #[tokio::test]
    async fn the_limit_of_a_principal_removes_only_its_own_runs() {
        let store = InMemoryInterruptStore::new(8).max_runs_per_principal(2);
        // The run of `b` expires first, and it still stays.
        store.insert("b", run_of(Some("b"), "b", 10)).await.unwrap();
        for (key, secs) in [("a1", 30), ("a2", 20), ("a3", 40)] {
            let run = run_of(Some("a"), key, secs);
            assert!(store.insert(key, run).await.unwrap());
        }
        assert!(has(&store, "b").await);
        assert!(has(&store, "a1").await);
        assert!(!has(&store, "a2").await);
        assert!(has(&store, "a3").await);
    }

    #[tokio::test]
    async fn a_full_store_takes_from_the_caller_that_uses_the_most() {
        let store = InMemoryInterruptStore::new(4).max_runs_per_principal(4);
        store.insert("b", run_of(Some("b"), "b", 10)).await.unwrap();
        // Requests with no principal are one caller.
        for i in 0..6 {
            let key = format!("none{i}");
            store
                .insert(&key, run_of(None, &key, 60 + i))
                .await
                .unwrap();
        }
        assert!(has(&store, "b").await);
        store.insert("c", run_of(Some("c"), "c", 5)).await.unwrap();
        assert!(has(&store, "b").await && has(&store, "c").await);
        assert_eq!(store.lock().len(), 4);
    }

    #[tokio::test]
    async fn an_entry_that_is_not_open_goes_first() {
        let store = InMemoryInterruptStore::new(2).max_runs_per_principal(2);
        store
            .insert("old", run_of(Some("a"), "old", -1))
            .await
            .unwrap();
        store.insert("a", run_of(Some("a"), "a", 60)).await.unwrap();
        store.insert("b", run_of(Some("b"), "b", 60)).await.unwrap();
        assert!(!has(&store, "old").await);
        assert!(has(&store, "a").await && has(&store, "b").await);
    }

    #[tokio::test]
    async fn the_store_has_a_limit_in_bytes() {
        let big = |principal, id: &str| InterruptedRun {
            answered: vec!["x".repeat(4000)],
            ..run_of(Some(principal), id, 60)
        };
        let store = InMemoryInterruptStore::new(100).max_bytes(20_000);
        store.insert("b", run_of(Some("b"), "b", 10)).await.unwrap();
        for i in 0..20 {
            let key = format!("a{i}");
            assert!(store.insert(&key, big("a", &key)).await.unwrap());
            let bytes: usize = store.lock().values().map(|e| e.json.len()).sum();
            assert!(bytes <= 20_000, "{bytes}");
        }
        assert!(has(&store, "b").await && has(&store, "a19").await);
        let too_large = InterruptedRun {
            answered: vec!["x".repeat(20_000)],
            ..run_of(Some("c"), "c", 60)
        };
        assert!(store.insert("c", too_large).await.is_err());
        assert!(has(&store, "b").await && has(&store, "a19").await);
    }

    /// The new run counts for its caller. If the caller then uses the most, the store
    /// refuses the run and removes nothing.
    #[tokio::test]
    async fn a_large_new_run_does_not_remove_the_runs_of_a_caller_that_uses_less() {
        let sized = |principal, id: &str, size| InterruptedRun {
            answered: vec!["x".repeat(size)],
            ..run_of(Some(principal), id, 60)
        };
        let store = InMemoryInterruptStore::new(100).max_bytes(20_000);
        store.insert("a", sized("a", "a", 4_000)).await.unwrap();
        store.insert("b", sized("b", "b", 4_000)).await.unwrap();
        assert!(store.insert("a2", sized("a", "a2", 12_000)).await.unwrap());
        assert!(!has(&store, "a").await && has(&store, "b").await);

        let store = InMemoryInterruptStore::new(100).max_bytes(12_000);
        for key in ["b1", "b2", "b3"] {
            store.insert(key, sized("b", key, 3_000)).await.unwrap();
        }
        // To take one run of `b` is permitted, but it is not sufficient.
        assert!(store.insert("a", sized("a", "a", 8_500)).await.is_err());
        for key in ["b1", "b2", "b3"] {
            assert!(has(&store, key).await, "{key}");
        }
        assert!(!has(&store, "a").await);
        assert!(store.insert("a", sized("a", "a", 3_500)).await.unwrap());
        assert_eq!(store.lock().len(), 3);
    }

    /// The handler and the claim both add the ids of the run.
    #[test]
    fn an_answered_interrupt_uses_one_place_in_the_history() {
        let mut thread = thread(None, "t");
        let run = run("a", 60);
        thread.set_answered(&run);
        assert_eq!(thread.answered_with(&run), ["i1", "i2"]);
    }

    #[test]
    fn each_interrupt_needs_exactly_one_answer() {
        let run = run("a", 60);
        assert_eq!(code_of(&run, json!([answer("i1", true)])), "PARTIAL_RESUME");
        assert_eq!(
            code_of(&run, json!([answer("i1", true), answer("i1", true)])),
            "INTERRUPT_RESUME_ERROR"
        );
        assert_eq!(
            code_of(
                &run,
                json!([answer("i1", true), answer("i2", true), answer("i3", true)])
            ),
            "UNKNOWN_INTERRUPT_ID"
        );
        // The order of the answers has no effect: the id connects them.
        let resolutions = run
            .resolutions(
                &thread(None, "t"),
                &entries(json!([answer("i2", false), answer("i1", true)])),
                Timestamp::now(),
            )
            .unwrap();
        assert_eq!(resolutions[0], ("i1".to_owned(), ToolResolution::Approved));
        assert_eq!(resolutions[1].0, "i2");
        assert!(matches!(resolutions[1].1, ToolResolution::Denied { .. }));
    }

    #[test]
    fn only_the_approved_flag_is_an_answer() {
        for payload in [
            None,
            Some(json!(null)),
            Some(json!(true)),
            Some(json!({})),
            Some(json!({"approved": "true"})),
            Some(json!({"approved": 1})),
            Some(json!({"decisions": [{"type": "approve"}]})),
            Some(json!({"approved": true, "editedArgs": {"target": "changed"}})),
        ] {
            let mut entry = json!({"interruptId": "i1", "status": "resolved"});
            if let Some(payload) = payload {
                entry["payload"] = payload;
            }
            assert_eq!(approved(&entries(json!([entry]))[0]), None, "{entry}");
        }
        let cancelled =
            json!({"interruptId": "i1", "status": "cancelled", "payload": {"approved": true}});
        assert_eq!(approved(&entries(json!([cancelled]))[0]), Some(false));
    }

    #[test]
    fn an_expired_run_can_only_be_denied() {
        let run = run("a", -1);
        assert_eq!(
            code_of(&run, json!([answer("i1", false), answer("i2", true)])),
            "INTERRUPT_EXPIRED"
        );
        let denied = json!([answer("i1", false), {"interruptId": "i2", "status": "cancelled"}]);
        assert!(run
            .resolutions(&thread(None, "t"), &entries(denied), Timestamp::now())
            .is_ok());
    }

    /// The context provider can need time between the check and the claim.
    #[tokio::test]
    async fn an_approval_that_expires_after_the_check_is_refused_and_stays_open() {
        let interrupts = AgUiInterrupts::in_memory();
        let store = Arc::clone(&interrupts.store);
        let thread = thread(None, "t");
        let mut run = run("a", 60);
        store.insert(&thread.key, run.clone()).await.unwrap();
        run.expires_at = Timestamp::now();
        let mut resume = Resume {
            run,
            resolutions: vec![("i1".to_owned(), ToolResolution::Approved)],
        };
        let refusal = interrupts.claim(&thread, &resume).await.unwrap_err();
        assert_eq!(refusal.code, Some("INTERRUPT_EXPIRED"));
        assert!(store.get(&thread.key).await.unwrap().is_some());

        let reason = "no".to_owned();
        resume.resolutions[0].1 = ToolResolution::Denied { reason };
        assert!(interrupts.claim(&thread, &resume).await.is_ok());
    }

    #[test]
    fn a_run_survives_serialization_and_debug_shows_no_content() {
        let mut run = run("a", 60);
        run.events = vec![SessionEvent::UserMessage {
            content: vec![paigasus_helikon_core::ContentPart::Text {
                text: "secret".to_owned(),
            }],
            ts: Timestamp::now(),
        }];
        let text = serde_json::to_string(&run).unwrap();
        let back: InterruptedRun = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), text);
        assert!(!format!("{run:?}").contains("secret"));
    }
}
