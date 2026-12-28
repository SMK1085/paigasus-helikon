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
//!    time, only one gets it, and only that one starts a run.
//!
//! # What the client cannot change
//!
//! The tool, the arguments and the conversation of a resumed run come from the store.
//! The client gives only one decision for each interrupt.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::http::StatusCode;
use jiff::{SignedDuration, Timestamp};
use paigasus_helikon_core::{
    open_deferrals, ApprovalHandler, ApprovalOutcome, PendingToolCall, RunContext, Session,
    SessionEvent, ToolResolution,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    agui::{
        map::EventMapper,
        types::{Refusal, ResumeEntry, ResumeStatus},
    },
    error::AgentCoreError,
};

/// The keep time of an interrupt when the developer sets none.
const DEFAULT_KEEP_TIME: Duration = Duration::from_secs(24 * 60 * 60);

/// The number of interrupted runs that [`AgUiInterrupts::in_memory`] keeps.
const DEFAULT_MAX_RUNS: usize = 1024;

/// The error codes. The Strands adapter for AG-UI uses the same texts.
mod code {
    pub(super) const PENDING: &str = "PENDING_INTERRUPTS";
    pub(super) const UNKNOWN: &str = "UNKNOWN_INTERRUPT_ID";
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
/// agent controls the approvals. If your `AuthLayer` puts a
/// [`Principal`](paigasus_helikon_runtime_axum::Principal) into the request, an
/// interrupt belongs to that principal, and a different one cannot answer it.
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

    /// Let a call that needs an approval end the run.
    pub(crate) fn enable<Ctx: Send + Sync + 'static>(ctx: RunContext<Ctx>) -> RunContext<Ctx> {
        let ctx = if ctx.approval_handler().is_none() {
            ctx.with_approval_handler(Arc::new(AskClient))
        } else {
            ctx
        };
        ctx.with_deferred_tool_calls(true)
    }

    /// Compare a request with the open interrupts of its thread. `None` means a run
    /// that continues nothing.
    pub(crate) async fn check(
        &self,
        key: &str,
        resume: &[ResumeEntry],
    ) -> Result<Option<Resume>, Refusal> {
        let stored = self.store.get(key).await.map_err(store_failed)?;
        let now = Timestamp::now();
        match (stored, resume) {
            (None, []) => Ok(None),
            // Also the answer for a thread of a different caller, so the error does not
            // say that the interrupt exists.
            (None, _) => Err(unknown()),
            (Some(run), []) if run.expired(now) => {
                // The tool does not run. If a different request was faster, its run is
                // the owner of the interrupt, and this one continues nothing either.
                self.store.claim(key, &run.id).await.map_err(store_failed)?;
                Ok(None)
            }
            (Some(_), []) => Err(Refusal::with_code(
                StatusCode::CONFLICT,
                code::PENDING,
                "the thread has open interrupts: send `resume` with an answer for each",
            )),
            (Some(run), entries) => {
                let resolutions = run.resolutions(entries, now)?;
                Ok(Some(Resume { run, resolutions }))
            }
        }
    }

    /// Take the stored run, so that no other request can continue it.
    pub(crate) async fn claim(&self, key: &str, resume: &Resume) -> Result<(), Refusal> {
        // Again, because the context provider can need time after `check`.
        let approves = resume
            .resolutions
            .iter()
            .any(|(_, r)| matches!(r, ToolResolution::Approved));
        if approves && resume.run.expired(Timestamp::now()) {
            return Err(expired());
        }
        match self.store.claim(key, &resume.run.id).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(unknown()),
            Err(e) => Err(store_failed(e)),
        }
    }

    /// Store a run that ended with deferred `calls`, and return the last frames of its
    /// stream. If the run cannot be stored, they are an error and not an interrupt.
    pub(crate) async fn save(
        &self,
        key: &str,
        session: &dyn Session,
        calls: &[PendingToolCall],
        mapper: &mut EventMapper,
    ) -> Vec<Value> {
        // `SessionError` and `AgentCoreError` can name internal details.
        let internal = |error: &dyn fmt::Display| {
            tracing::error!(
                target: "paigasus::runtime_agentcore::agui",
                %error,
                "an interrupted run was not stored; its tool calls do not run"
            );
            (code::RESUME, "the server could not store the interrupt")
        };
        let stored = async {
            let events = session.events(None).await.map_err(|e| internal(&e))?;
            // The resume needs the raw calls of the log. A runner that does not write
            // them cannot continue the run.
            let open: HashSet<String> = open_deferrals(&events)
                .iter()
                .map(|c| c.deferral_id().to_owned())
                .collect();
            let ids: HashSet<String> = calls.iter().map(|c| c.deferral_id().to_owned()).collect();
            if ids.is_empty() || open != ids {
                return Err(internal(&"the runner did not record the deferred calls"));
            }
            let run = InterruptedRun {
                id: Uuid::new_v4().to_string(),
                expires_at: SignedDuration::try_from(self.keep_time)
                    .ok()
                    .and_then(|keep| Timestamp::now().checked_add(keep).ok())
                    .unwrap_or(Timestamp::MAX),
                interrupts: calls
                    .iter()
                    .map(|c| OpenInterrupt {
                        id: c.deferral_id().to_owned(),
                        call_id: c.call_id().to_owned(),
                        tool_call_id: mapper.agui_id_of(c.call_id()),
                    })
                    .collect(),
                used_tool_call_ids: mapper.used_ids().clone(),
                events,
            };
            let expires_at = run.expires_at;
            match self.store.insert(key, run).await {
                Ok(true) => Ok(expires_at),
                Ok(false) => Err((
                    code::PENDING,
                    "a different run of this thread already waits for an approval",
                )),
                Err(e) => Err(internal(&e)),
            }
        }
        .await;
        match stored {
            Ok(expires_at) => mapper.interrupted(calls, &expires_at.to_string()),
            Err((code, message)) => mapper.failed(code, message),
        }
    }
}

/// An answer for an interrupt that this thread does not have (any more).
fn unknown() -> Refusal {
    Refusal::with_code(
        StatusCode::CONFLICT,
        code::UNKNOWN,
        "the thread has no such open interrupt: it does not exist, it was answered \
         before, or the server lost it. The tool did not run because of this request",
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
    expires_at: Timestamp,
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
    /// The random id of this entry, for [`InterruptStore::claim`]. The client never
    /// sees it.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The end of the time in which the calls can be approved.
    pub fn expires_at(&self) -> Timestamp {
        self.expires_at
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
                return Err(unknown());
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
    match entry.payload.as_ref()?.as_object()? {
        payload if payload.len() == 1 => payload.get("approved")?.as_bool(),
        _ => None,
    }
}

/// Keeps the runs that wait for an approval. One key has at most one such run.
///
/// The server makes the key from the thread id and, if there is one, the authenticated
/// principal. A key can hold any text that a client sends as its thread id.
///
/// # What an implementation must guarantee
///
/// [`claim`](InterruptStore::claim) is the reason that an approved tool runs at most one
/// time. It must be atomic for all replicas that use the store. In SQL, one
/// `DELETE FROM … WHERE key = … AND id = …` with a check of the row count is sufficient.
/// A read and then a delete is not.
///
/// When a method fails, the server starts no run.
#[async_trait]
pub trait InterruptStore: Send + Sync {
    /// Store `run` if `key` has no run, or only one whose
    /// [`expires_at`](InterruptedRun::expires_at) is over. Returns `false`, and changes
    /// nothing, if `key` has a run that is not expired.
    ///
    /// # Errors
    ///
    /// Returns [`AgentCoreError::Internal`] if the backing store fails.
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError>;

    /// The run of `key`, also when it is expired. The store keeps it.
    ///
    /// A store can delete expired runs at any time. A denial of such a run then gets the
    /// error for an unknown interrupt.
    ///
    /// # Errors
    ///
    /// Returns [`AgentCoreError::Internal`] if the backing store fails.
    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError>;

    /// Atomically remove the run of `key` if its [`id`](InterruptedRun::id) is `id`.
    /// Returns `true` only to the one caller that removed it.
    ///
    /// # Errors
    ///
    /// Returns [`AgentCoreError::Internal`] if the backing store fails.
    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError>;
}

/// Keeps interrupted runs in the memory of one process.
///
/// It is for tests and development. A restart loses all open interrupts, and replicas do
/// not share them. At the limit, a new run replaces the one that expires first. An
/// answer for a lost interrupt gets an error, and the tool does not run.
#[derive(Debug)]
pub struct InMemoryInterruptStore {
    runs: Mutex<HashMap<String, InterruptedRun>>,
    max_runs: usize,
}

impl InMemoryInterruptStore {
    /// Keep at most `max_runs` interrupted runs. A value of 0 counts as 1.
    ///
    /// Each run holds its whole conversation, so the limit also bounds the memory: a
    /// request body can have 2 MiB.
    pub fn new(max_runs: usize) -> Self {
        Self {
            runs: Mutex::default(),
            max_runs: max_runs.max(1),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, InterruptedRun>> {
        self.runs.lock().expect("interrupt store mutex poisoned")
    }
}

#[async_trait]
impl InterruptStore for InMemoryInterruptStore {
    async fn insert(&self, key: &str, run: InterruptedRun) -> Result<bool, AgentCoreError> {
        let mut runs = self.lock();
        match runs.get(key) {
            Some(old) if !old.expired(Timestamp::now()) => return Ok(false),
            Some(_) => {}
            None if runs.len() >= self.max_runs => {
                let first = runs
                    .iter()
                    .min_by_key(|(_, run)| run.expires_at)
                    .map(|(key, _)| key.clone());
                if let Some(first) = first {
                    runs.remove(&first);
                    tracing::warn!(
                        target: "paigasus::runtime_agentcore::agui",
                        max_runs = self.max_runs,
                        "the interrupt store is full; the oldest open interrupt is lost"
                    );
                }
            }
            None => {}
        }
        runs.insert(key.to_owned(), run);
        Ok(true)
    }

    async fn get(&self, key: &str) -> Result<Option<InterruptedRun>, AgentCoreError> {
        Ok(self.lock().get(key).cloned())
    }

    async fn claim(&self, key: &str, id: &str) -> Result<bool, AgentCoreError> {
        let mut runs = self.lock();
        let found = runs.get(key).is_some_and(|run| run.id == id);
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

    fn run(id: &str, expires_in_secs: i64) -> InterruptedRun {
        InterruptedRun {
            id: id.to_owned(),
            expires_at: Timestamp::now() + SignedDuration::from_secs(expires_in_secs),
            interrupts: ["i1", "i2"]
                .map(|id| OpenInterrupt {
                    id: id.to_owned(),
                    call_id: format!("call-{id}"),
                    tool_call_id: format!("call-{id}"),
                })
                .to_vec(),
            used_tool_call_ids: HashSet::new(),
            events: Vec::new(),
        }
    }

    fn entries(value: Value) -> Vec<ResumeEntry> {
        serde_json::from_value(value).unwrap()
    }

    fn answer(id: &str, approved: bool) -> Value {
        json!({"interruptId": id, "status": "resolved", "payload": {"approved": approved}})
    }

    fn code_of(run: &InterruptedRun, resume: Value) -> &'static str {
        run.resolutions(&entries(resume), Timestamp::now())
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
        assert!(run.resolutions(&entries(denied), Timestamp::now()).is_ok());
    }

    /// The context provider can need time between the check and the claim.
    #[tokio::test]
    async fn an_approval_that_expires_after_the_check_is_refused_and_stays_open() {
        let interrupts = AgUiInterrupts::in_memory();
        let store = Arc::clone(&interrupts.store);
        let mut run = run("a", 60);
        store.insert("k", run.clone()).await.unwrap();
        run.expires_at = Timestamp::now();
        let mut resume = Resume {
            run,
            resolutions: vec![("i1".to_owned(), ToolResolution::Approved)],
        };
        let refusal = interrupts.claim("k", &resume).await.unwrap_err();
        assert_eq!(refusal.code, Some("INTERRUPT_EXPIRED"));
        assert!(store.get("k").await.unwrap().is_some());

        let reason = "no".to_owned();
        resume.resolutions[0].1 = ToolResolution::Denied { reason };
        assert!(interrupts.claim("k", &resume).await.is_ok());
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
