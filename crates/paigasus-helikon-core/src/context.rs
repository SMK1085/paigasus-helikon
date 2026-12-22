//! Run-scoped context types.
//!
//! [`RunContext`] carries user data, session handle, hook registry, tracer,
//! and cancellation token across the agent loop.

use std::sync::Arc;

use crate::DeferralSlot;
use crate::{
    ActionsHandle, AllowRule, ApprovalHandler, ApprovalOutcome, DenyRule, FailureSlot, Hook,
    PermissionDecision, PermissionMode, PermissionPolicy, RunConfig, Session, SessionState,
    ToolContext, ToolEffect,
};

/// Carries the per-run state shared across the agent loop, tools,
/// guardrails, and hooks.
///
/// `RunContext` does **not** implement `Default` — a context without a
/// session handle is meaningless. Construct via [`RunContext::new`].
///
/// # Example
///
/// ```
/// use std::sync::Arc;
/// use async_trait::async_trait;
/// use paigasus_helikon_core::{
///     CancellationToken, ConversationSnapshot, HookRegistry, RunContext,
///     SequenceId, Session, SessionError, SessionEvent, TracerHandle,
/// };
///
/// struct NoopSession;
/// #[async_trait]
/// impl Session for NoopSession {
///     async fn append(&self, _: &[SessionEvent]) -> Result<(), SessionError> { Ok(()) }
///     async fn events(&self, _: Option<SequenceId>) -> Result<Vec<SessionEvent>, SessionError> {
///         Ok(Vec::new())
///     }
///     async fn snapshot(&self) -> Result<ConversationSnapshot, SessionError> {
///         Ok(ConversationSnapshot::default())
///     }
/// }
///
/// let _ctx: RunContext<()> = RunContext::new(
///     Arc::new(()),
///     Arc::new(NoopSession),
///     HookRegistry::<()>::new(),
///     TracerHandle::default(),
///     CancellationToken::new(),
/// );
/// ```
pub struct RunContext<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    user_ctx: Arc<Ctx>,
    session: Arc<dyn Session>,
    hooks: HookRegistry<Ctx>,
    tracer: TracerHandle,
    cancel: CancellationToken,
    /// Per-invocation execution policy, injected by a `Runner` (e.g.
    /// `TokioRunner`). This is the runner-injection channel, **not** general
    /// context state: it is deliberately NOT surfaced into [`ToolContext`] by
    /// [`RunContext::to_tool_context`]. `None` when an agent is run directly
    /// without a runner.
    run_config: Option<RunConfig>,
    /// Out-of-band carrier for the run's terminal structured [`crate::AgentError`].
    /// Written by [`crate::Agent::run`] at the moment of failure; read at the
    /// boundary by a [`crate::Runner`] / [`crate::RunResultStreaming`]. Like
    /// `run_config`, it is **not** projected into [`ToolContext`].
    failure: FailureSlot,
    /// Agent-nesting depth: 0 for a top-level run, incremented by
    /// [`RunContext::handoff_child`] and by `AgentAsTool` for each nested
    /// agent run. Bounded by [`crate::RunConfig::max_agent_depth`].
    agent_depth: u32,
    /// Run-scoped coordination KV shared across sub-agents (SMA-325). Shared by
    /// `subagent_child` / `handoff_child`; **not** projected as isolated.
    state: SessionState,
    /// Control side-channel a tool writes (e.g. `escalate`). A **fresh** handle
    /// per `subagent_child`, so a `LoopAgent` reads only the current sub-run's signal.
    actions: ActionsHandle,
    /// How the permission layer governs tool calls for this run.
    /// Monotonic on `Bypass`: once set, it cannot be downgraded.
    permission_mode: PermissionMode,
    /// Optional `canUseTool` policy, evaluated after deny rules and mode.
    permission_policy: Option<Arc<dyn PermissionPolicy<Ctx>>>,
    /// Deny rules evaluated before mode (override even `Bypass`).
    deny_rules: Vec<DenyRule>,
    /// Allow rules evaluated after deny+guard, before mode (positive
    /// short-circuit in any mode; the only path to Allow under `DontAsk`).
    allow_rules: Vec<AllowRule>,
    /// Resolves `AskUser` decisions; `None` → deny by default.
    approval_handler: Option<Arc<dyn ApprovalHandler>>,
    /// User-supplied guard rules, evaluated before mode (can Ask or Deny).
    guard_rules: Vec<crate::GuardRule>,
    /// Whether the built-in guards (destructive and privilege escalation) are
    /// consulted.
    default_guards: bool,
    /// Whether tool output is redacted before re-entering context.
    redact_output: bool,
    /// Extra secret values to redact, beyond the auto-sourced env set.
    extra_secrets: Vec<String>,
    /// Whether a `Defer` decision may end the run with `RunDeferred`.
    /// Opt-in; a handoff child inherits it, a sub-agent child clears it.
    deferred_tool_calls: bool,
    /// Agent names from the root agent to the current agent. Extended on
    /// each handoff; empty for a sub-agent child.
    handoff_path: Vec<String>,
    /// Where a run records the tool calls it deferred. Shared with handoff
    /// children, fresh for sub-agent children.
    deferrals: DeferralSlot,
    /// Optional turn-boundary checkpoint, called by the agent loop between
    /// the tool results of one turn and the next model call. Inherited by
    /// `handoff_child`, cleared by `subagent_child`, and **not** projected
    /// into [`ToolContext`].
    turn_checkpoint: Option<Arc<dyn crate::TurnCheckpoint<Ctx>>>,
}

/// How the ask points of the authorization pipeline (each guard `Ask` and a
/// policy `AskUser` or `Defer`) resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AskPoints {
    /// Normal authorization: each ask point calls the approval handler.
    Ask,
    /// Re-check of an approved deferred call: every ask point counts as answered.
    Answered,
}

/// The detailed result of the authorization pipeline.
#[derive(Debug, Clone)]
pub(crate) enum Authorization {
    /// Run the call with its args.
    Allow,
    /// Run the call with these args.
    Replace {
        /// The replacement args from the policy.
        args: serde_json::Value,
    },
    /// Do not run the call.
    Deny {
        /// The denial reason.
        reason: String,
    },
    /// Only with `AskPoints::Ask` and the flag on. `args` are the effective args
    /// (the policy's replaced args when a `Replace` met the deferred mark).
    Defer {
        /// The distinct prompts of the deferred ask points, joined with `"\n"`.
        prompt: String,
        /// The effective args of the call.
        args: serde_json::Value,
    },
}

/// The deferred mark of one authorization, and the prompts that set it.
#[derive(Debug, Default)]
struct DeferMark {
    mark: bool,
    prompts: Vec<String>,
}

impl DeferMark {
    /// Set the mark and record `prompt` (once; the pipeline order is kept).
    fn defer(&mut self, prompt: &str) {
        self.mark = true;
        if !self.prompts.iter().any(|p| p == prompt) {
            self.prompts.push(prompt.to_owned());
        }
    }
}

impl<Ctx> RunContext<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    /// Construct a new [`RunContext`].
    pub fn new(
        user_ctx: Arc<Ctx>,
        session: Arc<dyn Session>,
        hooks: HookRegistry<Ctx>,
        tracer: TracerHandle,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            user_ctx,
            session,
            hooks,
            tracer,
            cancel,
            run_config: None,
            failure: FailureSlot::new(),
            agent_depth: 0,
            state: SessionState::new(),
            actions: ActionsHandle::new(),
            permission_mode: PermissionMode::Default,
            permission_policy: None,
            deny_rules: Vec::new(),
            allow_rules: Vec::new(),
            approval_handler: None,
            guard_rules: Vec::new(),
            default_guards: true,
            redact_output: true,
            extra_secrets: Vec::new(),
            deferred_tool_calls: false,
            handoff_path: Vec::new(),
            deferrals: DeferralSlot::new(),
            turn_checkpoint: None,
        }
    }

    /// Zero-config context for the common ephemeral case: in-memory session,
    /// no hooks, default tracer, fresh cancellation token. Takes the user
    /// context **by value** and wraps it in an `Arc` internally, so the unit
    /// case is simply `RunContext::ephemeral(())`.
    ///
    /// # Example
    ///
    /// ```
    /// use paigasus_helikon_core::RunContext;
    ///
    /// let ctx: RunContext<()> = RunContext::ephemeral(());
    /// assert!(ctx.hooks().is_empty());
    /// ```
    pub fn ephemeral(user_ctx: Ctx) -> Self {
        Self::ephemeral_shared(Arc::new(user_ctx))
    }

    /// As [`RunContext::ephemeral`], but takes a pre-built `Arc<Ctx>` to
    /// **share** one user context across several ephemeral runs (e.g. a
    /// request-scoped server sharing an `Arc<AppCtx>`) without cloning it.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use paigasus_helikon_core::RunContext;
    ///
    /// struct AppCtx;
    /// let app = Arc::new(AppCtx);
    /// let _ctx = RunContext::ephemeral_shared(Arc::clone(&app));
    /// ```
    pub fn ephemeral_shared(user_ctx: Arc<Ctx>) -> Self {
        Self::new(
            user_ctx,
            Arc::new(crate::MemorySession::new()),
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
    }

    /// Replace the session handle. Pairs with [`RunContext::ephemeral`] to
    /// install a persistent session over the in-memory default.
    ///
    /// # Example
    ///
    /// ```
    /// use std::sync::Arc;
    /// use paigasus_helikon_core::{MemorySession, RunContext, TracerHandle};
    ///
    /// let _ctx: RunContext<()> = RunContext::ephemeral(())
    ///     .with_session(Arc::new(MemorySession::new()))
    ///     .with_tracer(TracerHandle::builder().with_session_id("s").build());
    /// ```
    pub fn with_session(mut self, session: Arc<dyn Session>) -> Self {
        self.session = session;
        self
    }

    /// Replace the hook registry.
    pub fn with_hooks(mut self, hooks: HookRegistry<Ctx>) -> Self {
        self.hooks = hooks;
        self
    }

    /// Replace the tracer handle (e.g. a populated [`TracerHandle::builder`]).
    pub fn with_tracer(mut self, tracer: TracerHandle) -> Self {
        self.tracer = tracer;
        self
    }

    /// Replace the cancellation token (e.g. to share one across runs).
    ///
    /// Intended for the builder chain on a freshly constructed context. It
    /// swaps the token wholesale and does **not** retroactively re-link any
    /// child tokens already derived via `handoff_child` / `subagent_child` /
    /// `to_tool_context` — so it is not a mid-run cancel swap.
    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// Borrow the user context.
    pub fn user_ctx(&self) -> &Arc<Ctx> {
        &self.user_ctx
    }
    /// Borrow the session handle.
    pub fn session(&self) -> &Arc<dyn Session> {
        &self.session
    }
    /// Borrow the hook registry.
    pub fn hooks(&self) -> &HookRegistry<Ctx> {
        &self.hooks
    }
    /// Borrow the tracer handle.
    pub fn tracer(&self) -> &TracerHandle {
        &self.tracer
    }
    /// Borrow the cancellation token.
    pub fn cancel(&self) -> &CancellationToken {
        &self.cancel
    }

    /// Borrow the run-scoped [`SessionState`] shared across sub-agents.
    pub fn state(&self) -> &SessionState {
        &self.state
    }
    /// Borrow the [`ActionsHandle`] for this (sub-)run.
    pub fn actions(&self) -> &ActionsHandle {
        &self.actions
    }

    /// Borrow the per-invocation [`RunConfig`], if a runner installed one.
    pub fn run_config(&self) -> Option<&RunConfig> {
        self.run_config.as_ref()
    }

    /// Clone the handle to this run's [`FailureSlot`].
    ///
    /// A [`crate::Runner`] clones this **before** moving the context into
    /// [`crate::Agent::run`] (the same way it clones `cancel` / `session`), then
    /// reads the structured error after the run's event stream drains.
    pub fn failure_handle(&self) -> FailureSlot {
        self.failure.clone()
    }

    /// Allow or forbid ending the run with `RunDeferred` when a tool call
    /// gets a `Defer` decision (consuming builder). The default is `false`.
    ///
    /// - A direct `agent.run(ctx, input)` with the flag on can end with
    ///   `RunDeferred`. Only a runner that supports deferral can resume it.
    /// - A `PreToolUse` hook that adds a secret to the arguments of a call
    ///   that can defer makes the secret persist in the session store.
    /// - A runtime without deferral support clears the flag.
    pub fn with_deferred_tool_calls(mut self, enabled: bool) -> Self {
        self.deferred_tool_calls = enabled;
        self
    }

    /// Whether a `Defer` decision may end the run with `RunDeferred`.
    pub fn deferred_tool_calls_enabled(&self) -> bool {
        self.deferred_tool_calls
    }

    /// Agent names from the root agent to the current agent.
    pub fn handoff_path(&self) -> &[String] {
        &self.handoff_path
    }

    /// Add an agent name to the end of the handoff path.
    pub(crate) fn push_handoff_path(&mut self, agent: impl Into<String>) {
        self.handoff_path.push(agent.into());
    }

    /// Clone the handle to the slot where this run records deferred tool calls.
    ///
    /// This is runner plumbing. It gives the session recorder the raw
    /// effective arguments of each deferred call.
    pub fn deferral_handle(&self) -> DeferralSlot {
        self.deferrals.clone()
    }

    /// Nesting depth that produced this context (0 at top level).
    pub fn agent_depth(&self) -> u32 {
        self.agent_depth
    }

    /// Stamp an explicit nesting depth. Used by `AgentAsTool` when it builds
    /// the isolated sub-context for its wrapped agent.
    pub fn with_agent_depth(mut self, depth: u32) -> Self {
        self.agent_depth = depth;
        self
    }

    /// Install the run-scoped [`SessionState`]. Used by `AgentAsTool` to build
    /// the fire-only context for `OnSubagentStop` so hooks observe the parent's
    /// shared `state` rather than a fresh one.
    pub(crate) fn with_state(mut self, state: SessionState) -> Self {
        self.state = state;
        self
    }

    /// A context for a handed-off sub-run. A handoff *continues the same
    /// logical run*, so the child **shares** session, hooks, cancel token,
    /// failure slot, and run config (including per-invocation limits like
    /// `max_turns` / `timeout`) — with `agent_depth` incremented by one.
    /// (Distinct from `AgentAsTool`, which builds an isolated context.)
    ///
    /// The increment saturates: depth is bounded far below `u32::MAX` by the
    /// driver's `max_agent_depth` guard, so saturating is purely defensive.
    pub fn handoff_child(&self) -> Self {
        Self {
            user_ctx: Arc::clone(&self.user_ctx),
            session: Arc::clone(&self.session),
            hooks: self.hooks.clone(),
            tracer: self.tracer.clone(),
            cancel: self.cancel.clone(),
            run_config: self.run_config.clone(),
            failure: self.failure.clone(),
            agent_depth: self.agent_depth.saturating_add(1),
            state: self.state.clone(),
            actions: self.actions.clone(),
            permission_mode: self.permission_mode,
            permission_policy: self.permission_policy.clone(),
            deny_rules: self.deny_rules.clone(),
            allow_rules: self.allow_rules.clone(),
            approval_handler: self.approval_handler.clone(),
            guard_rules: self.guard_rules.clone(),
            default_guards: self.default_guards,
            redact_output: self.redact_output,
            extra_secrets: self.extra_secrets.clone(),
            deferred_tool_calls: self.deferred_tool_calls,
            handoff_path: self.handoff_path.clone(),
            deferrals: self.deferrals.clone(),
            turn_checkpoint: self.turn_checkpoint.clone(),
        }
    }

    /// A context for one sub-agent of a workflow agent (`SequentialAgent`,
    /// `ParallelAgent`, `LoopAgent`). **Shares** the run-scoped `state`, session,
    /// cancel token, tracer, user context, and run config; gets a **fresh**
    /// `FailureSlot` and a **fresh** `ActionsHandle` (so the workflow agent reads
    /// only this sub-run's failure / escalate); `agent_depth` incremented by one.
    pub fn subagent_child(&self) -> Self {
        Self {
            user_ctx: Arc::clone(&self.user_ctx),
            session: Arc::clone(&self.session),
            hooks: self.hooks.clone(),
            tracer: self.tracer.clone(),
            cancel: self.cancel.clone(),
            run_config: self.run_config.clone(),
            failure: FailureSlot::new(),
            agent_depth: self.agent_depth.saturating_add(1),
            state: self.state.clone(),
            actions: ActionsHandle::new(),
            permission_mode: self.permission_mode,
            permission_policy: self.permission_policy.clone(),
            deny_rules: self.deny_rules.clone(),
            allow_rules: self.allow_rules.clone(),
            approval_handler: self.approval_handler.clone(),
            guard_rules: self.guard_rules.clone(),
            default_guards: self.default_guards,
            redact_output: self.redact_output,
            extra_secrets: self.extra_secrets.clone(),
            deferred_tool_calls: false,
            handoff_path: Vec::new(),
            deferrals: DeferralSlot::new(),
            turn_checkpoint: None,
        }
    }

    /// Install the per-invocation [`RunConfig`] (consuming builder). A
    /// [`crate::Runner`] calls this before [`crate::Agent::run`].
    pub fn with_run_config(mut self, config: RunConfig) -> Self {
        self.run_config = Some(config);
        self
    }

    /// Set the permission mode — **tighten-only**. Loosening is refused:
    /// `DontAsk` is terminal (no transition off it), and `Bypass` may only
    /// tighten to `DontAsk`, never loosen. All other transitions apply.
    pub fn with_permission_mode(mut self, mode: PermissionMode) -> Self {
        use PermissionMode::*;
        let allowed = match (self.permission_mode, mode) {
            (DontAsk, _) => false,
            (Bypass, DontAsk) => true,
            (Bypass, _) => false,
            _ => true,
        };
        if allowed {
            self.permission_mode = mode;
        }
        self
    }

    /// Install the run's permission policy (`canUseTool`).
    pub fn with_permission_policy(mut self, policy: Arc<dyn PermissionPolicy<Ctx>>) -> Self {
        self.permission_policy = Some(policy);
        self
    }

    /// Install deny rules, evaluated before mode (override even `Bypass`).
    pub fn with_deny_rules(mut self, rules: Vec<DenyRule>) -> Self {
        self.deny_rules = rules;
        self
    }

    /// Install allow rules (positive short-circuit; see [`crate::AllowRule`]).
    pub fn with_allow_rules(mut self, rules: Vec<AllowRule>) -> Self {
        self.allow_rules = rules;
        self
    }

    /// Install the approval handler that resolves `AskUser` decisions.
    pub fn with_approval_handler(mut self, handler: Arc<dyn ApprovalHandler>) -> Self {
        self.approval_handler = Some(handler);
        self
    }

    /// Install the turn-boundary checkpoint (consuming builder). See
    /// [`crate::TurnCheckpoint`].
    pub fn with_turn_checkpoint(mut self, cp: Arc<dyn crate::TurnCheckpoint<Ctx>>) -> Self {
        self.turn_checkpoint = Some(cp);
        self
    }

    /// Remove the turn-boundary checkpoint (consuming builder).
    pub fn without_turn_checkpoint(mut self) -> Self {
        self.turn_checkpoint = None;
        self
    }

    /// The installed turn-boundary checkpoint, if any.
    pub fn turn_checkpoint(&self) -> Option<&Arc<dyn crate::TurnCheckpoint<Ctx>>> {
        self.turn_checkpoint.as_ref()
    }

    /// The current permission mode.
    pub fn permission_mode(&self) -> PermissionMode {
        self.permission_mode
    }

    /// The run's permission policy, if installed.
    pub fn permission_policy(&self) -> Option<&Arc<dyn PermissionPolicy<Ctx>>> {
        self.permission_policy.as_ref()
    }

    /// The run's deny rules.
    pub fn deny_rules(&self) -> &[DenyRule] {
        &self.deny_rules
    }

    /// The run's allow rules.
    pub fn allow_rules(&self) -> &[AllowRule] {
        &self.allow_rules
    }

    /// The run's approval handler, if installed.
    pub fn approval_handler(&self) -> Option<&Arc<dyn ApprovalHandler>> {
        self.approval_handler.as_ref()
    }

    /// Install user guard rules (evaluated before mode; can Ask or Deny).
    ///
    /// This replaces the list of an earlier call. Put all your guards in one
    /// `Vec`. It does not change the built-in guards, which run first. See
    /// [`RunContext::without_default_guards`].
    pub fn with_guard_rules(mut self, rules: Vec<crate::GuardRule>) -> Self {
        self.guard_rules = rules;
        self
    }

    /// Disable all the built-in guards (power-user opt-out): the destructive
    /// guards and the privilege escalation guard.
    ///
    /// To disable only one set, add the other set again with
    /// [`RunContext::with_guard_rules`]. See
    /// [`GuardRule::privilege_escalation_defaults`](crate::GuardRule::privilege_escalation_defaults)
    /// for an example.
    pub fn without_default_guards(mut self) -> Self {
        self.default_guards = false;
        self
    }

    /// Disable automatic secret redaction of tool output.
    pub fn without_output_redaction(mut self) -> Self {
        self.redact_output = false;
        self
    }

    /// Add extra secret values to redact from tool output. Additive: chained
    /// calls accumulate (earlier secrets are never dropped).
    pub fn with_extra_secrets(mut self, secrets: Vec<String>) -> Self {
        self.extra_secrets.extend(secrets);
        self
    }

    /// The run's user guard rules.
    pub fn guard_rules(&self) -> &[crate::GuardRule] {
        &self.guard_rules
    }

    /// Whether the built-in guards (destructive and privilege escalation) are
    /// active.
    pub fn default_guards(&self) -> bool {
        self.default_guards
    }

    /// Whether tool-output redaction is active.
    pub fn redact_output(&self) -> bool {
        self.redact_output
    }

    /// Extra secret values to redact.
    pub fn extra_secrets(&self) -> &[String] {
        &self.extra_secrets
    }

    /// Authorize one tool call on its effective args: deny rules › guard
    /// rules › allow rules › mode › policy › approval handler (`AskUser`
    /// resolved here, default Deny). Extracted from the loop driver so a
    /// durable runner (e.g. a Temporal activity) can authorize a tool call
    /// with exactly the same pipeline the ephemeral agent loop applies
    /// inline, without needing a borrow of the loop's private control-layer
    /// type.
    ///
    /// Returns [`PermissionDecision::Defer`] only when an ask point deferred
    /// and deferred tool calls are on for this run (see
    /// [`RunContext::with_deferred_tool_calls`]). With the flag off, a
    /// deferral is a `Deny`. The result is never `AskUser`.
    pub async fn authorize_tool(
        &self,
        tool: &str,
        effect: ToolEffect,
        args: &serde_json::Value,
    ) -> PermissionDecision {
        match self
            .authorize_tool_detailed(tool, effect, args, AskPoints::Ask)
            .await
        {
            Authorization::Allow => PermissionDecision::Allow,
            Authorization::Replace { args } => PermissionDecision::Replace { args },
            Authorization::Deny { reason } => PermissionDecision::Deny { reason },
            Authorization::Defer { prompt, .. } => PermissionDecision::Defer { prompt },
        }
    }

    /// The authorization pipeline with the detailed result (spec §4.3, §4.8).
    ///
    /// With [`AskPoints::Ask`], each ask point calls the approval handler, also
    /// after an earlier ask point deferred. A deferral sets the deferred mark;
    /// any `Deny` still wins, and every exit that would allow the call returns
    /// [`Authorization::Defer`] instead. With [`AskPoints::Answered`], every
    /// ask point counts as answered, the handler is never called, and the
    /// result is never `Defer`. A `Defer` becomes a `Deny` when deferred tool
    /// calls are off for this run.
    pub(crate) async fn authorize_tool_detailed(
        &self,
        tool: &str,
        effect: ToolEffect,
        args: &serde_json::Value,
        asks: AskPoints,
    ) -> Authorization {
        let mut mark = DeferMark::default();
        let decided = self
            .authorize_stages(tool, effect, args, asks, &mut mark)
            .await;
        let decided = match decided {
            deny @ Authorization::Deny { .. } => deny,
            other if !mark.mark => other,
            // The mark is set: an exit that would run the call defers it.
            Authorization::Allow => Authorization::Defer {
                prompt: mark.prompts.join("\n"),
                args: args.clone(),
            },
            Authorization::Replace { args: replaced } => Authorization::Defer {
                prompt: mark.prompts.join("\n"),
                args: replaced,
            },
            defer @ Authorization::Defer { .. } => defer,
        };
        match decided {
            Authorization::Defer { prompt, .. } if !self.deferred_tool_calls_enabled() => {
                Authorization::Deny {
                    reason: self.cannot_defer_reason(&prompt),
                }
            }
            other => other,
        }
    }

    /// The deny reason for a deferral that this run cannot keep.
    ///
    /// The reason reaches the `PermissionDenied` event and the model-facing
    /// tool result. A policy can make the prompt from the call arguments, so
    /// with output redaction on, the prompt is redacted with the run's secret
    /// set (as in the redacted event copy of a deferred call).
    pub(crate) fn cannot_defer_reason(&self, prompt: &str) -> String {
        let prompt = if self.redact_output() {
            let secrets = crate::redaction::SecretSet::from_env_and_extra(self.extra_secrets());
            crate::redaction::redact_str(prompt, &secrets)
        } else {
            prompt.to_owned()
        };
        format!("approval deferred, but this run cannot defer: {prompt}")
    }

    /// Resolve one ask point. Returns `Err(reason)` when the call must be
    /// denied, `Ok(())` when the ask point is cleared or deferred.
    async fn resolve_ask_point(
        &self,
        tool: &str,
        prompt: &str,
        args: &serde_json::Value,
        asks: AskPoints,
        mark: &mut DeferMark,
        no_handler_reason: impl FnOnce() -> String,
    ) -> Result<(), String> {
        if asks == AskPoints::Answered {
            // The host approved the deferred call: this ask point is answered.
            return Ok(());
        }
        let Some(handler) = self.approval_handler() else {
            return Err(no_handler_reason());
        };
        match handler.decide(tool, prompt, args).await {
            ApprovalOutcome::Allow => Ok(()),
            ApprovalOutcome::Deny { reason } => Err(reason),
            ApprovalOutcome::Defer => {
                mark.defer(prompt);
                Ok(())
            }
        }
    }

    /// The pipeline stages. Returns `Allow`, `Replace` or `Deny`, never
    /// `Defer`; deferrals go into `mark`, and the caller applies it.
    async fn authorize_stages(
        &self,
        tool: &str,
        effect: ToolEffect,
        args: &serde_json::Value,
        asks: AskPoints,
        mark: &mut DeferMark,
    ) -> Authorization {
        // 1. Deny rules — absolute, override even Bypass.
        if self.deny_rules().iter().any(|r| r.matches(tool, args)) {
            return Authorization::Deny {
                reason: format!("denied by deny rule: {tool}"),
            };
        }
        // 2. Guard rules — the built-in destructive guards and the privilege
        // escalation guard (unless opted out), then user guard rules. Run before
        // mode, so they beat Bypass; may Ask.
        let mut builtin = Vec::new();
        if self.default_guards() {
            builtin = crate::GuardRule::destructive_defaults();
            builtin.extend(crate::GuardRule::privilege_escalation_defaults());
        }
        for guard in builtin.iter().chain(self.guard_rules()) {
            if guard.matches(tool, args) {
                match guard.action() {
                    crate::GuardAction::Deny { reason } => {
                        return Authorization::Deny {
                            reason: reason.clone(),
                        };
                    }
                    crate::GuardAction::Ask { prompt } => {
                        // Approval (or a deferral) clears THIS guard only —
                        // continue the pipeline so later guards and the
                        // allow/mode/policy steps still apply. A matching allow
                        // rule may still short-circuit before mode/policy;
                        // approval itself is not a blanket authorization.
                        if let Err(reason) = self
                            .resolve_ask_point(tool, prompt, args, asks, mark, || {
                                format!("guarded command requires approval: {prompt}")
                            })
                            .await
                        {
                            return Authorization::Deny { reason };
                        }
                    }
                }
            }
        }
        // 3. Allow rules — positive short-circuit in ANY mode (after deny+guard,
        // before mode). A global per-tool/per-command pre-approval that skips
        // the policy AND any mode restriction (including Plan's read-only gate).
        // Deny and guard already ran, so this cannot resurrect a denied/guarded
        // call.
        // A deferred mark from step 2 turns this short-circuit into a deferral
        // (in the caller).
        if self.allow_rules().iter().any(|r| r.matches(tool, args)) {
            return Authorization::Allow;
        }
        // 4. Mode. With the mark set, `Bypass` and `AcceptEdits` defer (in the
        // caller): guards exist to beat `Bypass`.
        match self.permission_mode() {
            PermissionMode::Bypass => return Authorization::Allow,
            PermissionMode::Plan if effect != ToolEffect::ReadOnly => {
                return Authorization::Deny {
                    reason: format!("Plan mode forbids the side-effecting tool `{tool}`"),
                };
            }
            PermissionMode::AcceptEdits if effect == ToolEffect::Write => {
                return Authorization::Allow;
            }
            PermissionMode::DontAsk => {
                return Authorization::Deny {
                    reason: format!("DontAsk mode: no allow rule matched `{tool}`"),
                };
            }
            _ => {}
        }
        // 5. Policy (canUseTool). None ⇒ permissive.
        let decision = match self.permission_policy() {
            None => return Authorization::Allow,
            Some(policy) => policy.check(self, tool, args).await,
        };
        // 6. AskUser ⇒ approval handler (None ⇒ Deny); Defer ⇒ the mark.
        match decision {
            PermissionDecision::Allow => Authorization::Allow,
            PermissionDecision::Replace { args } => Authorization::Replace { args },
            PermissionDecision::Deny { reason } => Authorization::Deny { reason },
            PermissionDecision::AskUser { prompt } => {
                match self
                    .resolve_ask_point(tool, &prompt, args, asks, mark, || {
                        "no approval handler installed".to_owned()
                    })
                    .await
                {
                    Ok(()) => Authorization::Allow,
                    Err(reason) => Authorization::Deny { reason },
                }
            }
            PermissionDecision::Defer { prompt } => {
                // A policy deferral needs no handler. On re-check it counts as
                // answered.
                if asks == AskPoints::Ask {
                    mark.defer(&prompt);
                }
                Authorization::Allow
            }
        }
    }

    /// Clone the permission/guard/redaction config into a [`crate::tool::PermissionFields`]
    /// bundle for projection into a [`ToolContext`].
    pub(crate) fn clone_permission_fields(&self) -> crate::tool::PermissionFields<Ctx> {
        crate::tool::PermissionFields {
            mode: self.permission_mode,
            policy: self.permission_policy.clone(),
            deny_rules: self.deny_rules.clone(),
            allow_rules: self.allow_rules.clone(),
            approval_handler: self.approval_handler.clone(),
            guard_rules: self.guard_rules.clone(),
            default_guards: self.default_guards,
            redact_output: self.redact_output,
            extra_secrets: self.extra_secrets.clone(),
        }
    }

    /// Project the narrower [`ToolContext`] from this [`RunContext`].
    ///
    /// Tools receive `user_ctx`, `tracer`, and a **child** cancellation
    /// token. The child observes the parent's cancellation but tool-side
    /// `cancel()` calls only cancel the tool's subtree — they do not
    /// propagate back to the run.
    ///
    /// The agent loop calls this method once for each tool call. Each call
    /// gets its own child of the run token. A `cancel()` call from a tool
    /// cancels only the token of that call and the tokens made from it, for
    /// example an `AgentAsTool` sub-run. A cancel of the run reaches the
    /// token of every call. A runner that calls tools itself must make one
    /// [`ToolContext`] for each call.
    ///
    /// Tools do not see the session handle (the runner owns persistence). The
    /// run-level hook registry is projected as a `pub(crate)` carrier (for
    /// `agent_as_tool` to fire `OnSubagentStop`), but is not exposed to `Tool`
    /// impls — hooks fire around tool invocations, not from inside.
    pub fn to_tool_context(&self) -> ToolContext<Ctx> {
        let max_agent_depth = self
            .run_config
            .as_ref()
            .map(|c| c.max_agent_depth)
            .unwrap_or_else(|| RunConfig::default().max_agent_depth);
        ToolContext::new(
            Arc::clone(&self.user_ctx),
            self.tracer.clone(),
            self.cancel.child_token(),
            self.agent_depth,
            max_agent_depth,
        )
        .with_state(self.state.clone())
        .with_actions(self.actions.clone())
        .with_hooks(self.hooks.clone())
        .with_permissions(self.clone_permission_fields())
    }
}

#[cfg(test)]
mod runcontext_tests {
    use super::*;
    use crate::{MemorySession, RunConfig};
    use std::sync::Arc;

    fn pending() -> crate::PendingToolCall {
        crate::PendingToolCall::new("d", "c", "t", serde_json::json!({}), "p", vec![])
    }

    #[test]
    fn deferred_tool_calls_default_off_and_round_trips() {
        let c: RunContext<()> = RunContext::ephemeral(());
        assert!(!c.deferred_tool_calls_enabled());
        assert!(c
            .with_deferred_tool_calls(true)
            .deferred_tool_calls_enabled());
    }

    #[test]
    fn handoff_child_keeps_flag_and_path_and_shares_deferral_slot() {
        let mut p: RunContext<()> = RunContext::ephemeral(()).with_deferred_tool_calls(true);
        p.push_handoff_path("root");
        let c = p.handoff_child();
        assert!(c.deferred_tool_calls_enabled());
        assert_eq!(c.handoff_path(), &["root".to_owned()]);
        c.deferral_handle().record(vec![pending()]);
        assert_eq!(p.deferral_handle().calls().len(), 1);
    }

    #[test]
    fn subagent_child_clears_flag_path_and_slot() {
        let mut p: RunContext<()> = RunContext::ephemeral(()).with_deferred_tool_calls(true);
        p.push_handoff_path("root");
        let c = p.subagent_child();
        assert!(!c.deferred_tool_calls_enabled());
        assert!(c.handoff_path().is_empty());
        c.deferral_handle().record(vec![pending()]);
        assert!(p.deferral_handle().calls().is_empty());
    }

    struct ContinueCheckpoint;

    #[async_trait::async_trait]
    impl crate::TurnCheckpoint<()> for ContinueCheckpoint {
        async fn at_boundary(
            &self,
            _ctx: &RunContext<()>,
            _boundary: &crate::TurnBoundary,
        ) -> crate::CheckpointDecision {
            crate::CheckpointDecision::Continue
        }
    }

    #[test]
    fn turn_checkpoint_defaults_to_none() {
        assert!(RunContext::ephemeral(()).turn_checkpoint().is_none());
    }

    #[test]
    fn with_and_without_turn_checkpoint() {
        let cp: Arc<dyn crate::TurnCheckpoint<()>> = Arc::new(ContinueCheckpoint);
        let ctx = RunContext::ephemeral(()).with_turn_checkpoint(Arc::clone(&cp));
        assert!(Arc::ptr_eq(ctx.turn_checkpoint().unwrap(), &cp));
        let ctx = ctx.without_turn_checkpoint();
        assert!(ctx.turn_checkpoint().is_none());
    }

    #[test]
    fn handoff_child_shares_turn_checkpoint() {
        let cp: Arc<dyn crate::TurnCheckpoint<()>> = Arc::new(ContinueCheckpoint);
        let ctx = RunContext::ephemeral(()).with_turn_checkpoint(Arc::clone(&cp));
        let child = ctx.handoff_child();
        assert!(Arc::ptr_eq(child.turn_checkpoint().unwrap(), &cp));
    }

    #[test]
    fn subagent_child_drops_turn_checkpoint() {
        let cp: Arc<dyn crate::TurnCheckpoint<()>> = Arc::new(ContinueCheckpoint);
        let ctx = RunContext::ephemeral(()).with_turn_checkpoint(cp);
        assert!(ctx.subagent_child().turn_checkpoint().is_none());
    }

    #[test]
    fn failure_handle_shares_the_context_slot() {
        use crate::AgentError;
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            crate::HookRegistry::new(),
            crate::TracerHandle::default(),
            crate::CancellationToken::new(),
        );
        let handle = ctx.failure_handle();
        handle.set(AgentError::MaxTurnsExceeded(2));
        // A second handle from the same ctx observes the write.
        assert!(matches!(
            ctx.failure_handle().take(),
            Some(AgentError::MaxTurnsExceeded(2))
        ));
    }

    #[test]
    fn tracer_handle_builder_roundtrips_and_default_is_empty() {
        let empty = TracerHandle::default();
        assert!(empty.session_id().is_none());
        assert!(empty.user_id().is_none());
        assert!(empty.tags().is_empty());

        let h = TracerHandle::builder()
            .with_session_id("sess-1")
            .with_user_id("user-1")
            .with_tag("prod")
            .with_tag("beta")
            .build();
        assert_eq!(h.session_id(), Some("sess-1"));
        assert_eq!(h.user_id(), Some("user-1"));
        assert_eq!(h.tags(), &["prod", "beta"]);
    }

    #[test]
    fn with_run_config_round_trips_and_defaults_none() {
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        );
        assert!(ctx.run_config().is_none());

        let ctx =
            ctx.with_run_config(RunConfig::new().with_timeout(std::time::Duration::from_secs(1)));
        assert_eq!(
            ctx.run_config().unwrap().timeout,
            Some(std::time::Duration::from_secs(1))
        );
    }

    #[test]
    fn handoff_child_increments_depth_and_shares_failure_slot() {
        use crate::AgentError;
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        );
        assert_eq!(ctx.agent_depth(), 0);

        let child = ctx.handoff_child();
        assert_eq!(child.agent_depth(), 1);
        assert_eq!(child.handoff_child().agent_depth(), 2);

        // The child shares the parent's failure slot (so a failing target
        // reaches the parent's boundary).
        child.failure_handle().set(AgentError::MaxTurnsExceeded(2));
        assert!(matches!(
            ctx.failure_handle().take(),
            Some(AgentError::MaxTurnsExceeded(2))
        ));
    }

    #[test]
    fn with_agent_depth_sets_depth() {
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
        .with_agent_depth(5);
        assert_eq!(ctx.agent_depth(), 5);
    }

    #[test]
    fn to_tool_context_projects_depth_and_max() {
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
        .with_agent_depth(2)
        .with_run_config(RunConfig::new().with_max_agent_depth(5));

        let tc = ctx.to_tool_context();
        assert_eq!(tc.agent_depth(), 2);
        assert_eq!(tc.max_agent_depth(), 5);
    }

    #[test]
    fn to_tool_context_projects_state_and_actions() {
        use serde_json::json;
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        );
        ctx.state().set("k", "v");
        let tc = ctx.to_tool_context();
        assert_eq!(tc.state().get("k"), Some(json!("v")));
        tc.actions().escalate();
        assert!(
            ctx.actions().is_escalated(),
            "tool escalate reaches the run"
        );
    }

    #[test]
    fn permission_mode_defaults_to_default_and_setter_round_trips() {
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        );
        assert_eq!(ctx.permission_mode(), crate::PermissionMode::Default);
        let ctx = ctx.with_permission_mode(crate::PermissionMode::Plan);
        assert_eq!(ctx.permission_mode(), crate::PermissionMode::Plan);
    }

    #[test]
    fn bypass_cannot_be_downgraded() {
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
        .with_permission_mode(crate::PermissionMode::Bypass)
        .with_permission_mode(crate::PermissionMode::Plan); // no-op
        assert_eq!(ctx.permission_mode(), crate::PermissionMode::Bypass);
    }

    #[test]
    fn permission_mode_is_tighten_only() {
        use crate::PermissionMode::*;
        let base = || {
            RunContext::new(
                Arc::new(()),
                Arc::new(MemorySession::new()) as Arc<dyn Session>,
                HookRegistry::new(),
                TracerHandle::default(),
                CancellationToken::new(),
            )
        };
        // Bypass can tighten to DontAsk …
        assert_eq!(
            base()
                .with_permission_mode(Bypass)
                .with_permission_mode(DontAsk)
                .permission_mode(),
            DontAsk
        );
        // … but cannot loosen to Default/Plan.
        assert_eq!(
            base()
                .with_permission_mode(Bypass)
                .with_permission_mode(Default)
                .permission_mode(),
            Bypass
        );
        // DontAsk is terminal — no transition off it.
        assert_eq!(
            base()
                .with_permission_mode(DontAsk)
                .with_permission_mode(Bypass)
                .permission_mode(),
            DontAsk
        );
        assert_eq!(
            base()
                .with_permission_mode(DontAsk)
                .with_permission_mode(Default)
                .permission_mode(),
            DontAsk
        );
        // Normal modes still settable.
        assert_eq!(base().with_permission_mode(Plan).permission_mode(), Plan);
    }

    #[test]
    fn handoff_child_inherits_mode_and_keeps_bypass_sticky() {
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
        .with_permission_mode(crate::PermissionMode::Bypass);
        assert_eq!(
            ctx.handoff_child().permission_mode(),
            crate::PermissionMode::Bypass
        );
        assert_eq!(
            ctx.subagent_child().permission_mode(),
            crate::PermissionMode::Bypass
        );
    }

    #[test]
    fn to_tool_context_projects_permission_mode() {
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
        .with_permission_mode(crate::PermissionMode::Bypass);
        assert_eq!(
            ctx.to_tool_context().permission_mode(),
            crate::PermissionMode::Bypass
        );
    }

    #[test]
    fn guard_rules_default_on_and_inherit_through_children() {
        use crate::{GuardRule, PermissionMode};
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
        .with_permission_mode(PermissionMode::Bypass)
        .with_guard_rules(vec![GuardRule::destructive_defaults().remove(0)]);

        assert!(ctx.default_guards());
        assert_eq!(ctx.guard_rules().len(), 1);
        assert_eq!(ctx.handoff_child().guard_rules().len(), 1);
        assert_eq!(ctx.subagent_child().guard_rules().len(), 1);
        assert_eq!(ctx.to_tool_context().guard_rules().len(), 1);
        assert!(ctx.handoff_child().default_guards());
    }

    #[test]
    fn allow_rules_inherit_through_children() {
        use crate::AllowRule;
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
        .with_allow_rules(vec![AllowRule::tool("WebSearch")]);
        assert_eq!(ctx.allow_rules().len(), 1);
        assert_eq!(ctx.handoff_child().allow_rules().len(), 1);
        assert_eq!(ctx.subagent_child().allow_rules().len(), 1);
        // copy-site #3: the PermissionFields projection consumed by to_tool_context.
        // clone_permission_fields is pub(crate) and PermissionFields.allow_rules is
        // pub(crate), both reachable from this in-crate test module.
        assert_eq!(ctx.clone_permission_fields().allow_rules.len(), 1);
    }

    #[test]
    fn without_default_guards_disables_builtins() {
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        )
        .without_default_guards();
        assert!(!ctx.default_guards());
        assert!(!ctx.subagent_child().default_guards());
    }

    /// Records each prompt and approves the call.
    #[derive(Default)]
    struct RecordAndAllow(std::sync::Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl crate::ApprovalHandler for RecordAndAllow {
        async fn decide(
            &self,
            _tool: &str,
            prompt: &str,
            _args: &serde_json::Value,
        ) -> crate::ApprovalOutcome {
            self.0.lock().unwrap().push(prompt.to_owned());
            crate::ApprovalOutcome::Allow
        }
    }

    fn bypass() -> RunContext<()> {
        RunContext::ephemeral(()).with_permission_mode(crate::PermissionMode::Bypass)
    }

    /// The context without the privilege guard, as the rustdoc of
    /// `privilege_escalation_defaults` shows.
    fn bypass_with_the_opt_out() -> RunContext<()> {
        bypass()
            .without_default_guards()
            .with_guard_rules(crate::GuardRule::destructive_defaults())
    }

    async fn authorize_bash(ctx: &RunContext<()>, line: &str) -> PermissionDecision {
        let args = serde_json::json!({ "command": line });
        ctx.authorize_tool("Bash", ToolEffect::SideEffect, &args)
            .await
    }

    #[tokio::test]
    async fn the_privilege_guard_denies_without_a_handler_in_each_copy() {
        let ctx = bypass();
        for ctx in [ctx.handoff_child(), ctx.subagent_child(), ctx] {
            let decision = authorize_bash(&ctx, "sudo id").await;
            let PermissionDecision::Deny { reason } = decision else {
                panic!("{decision:?}");
            };
            assert!(
                reason.contains("guarded command requires approval: privilege escalation"),
                "{reason}"
            );
            assert!(ctx.to_tool_context().default_guards);
        }
    }

    #[tokio::test]
    async fn an_approval_clears_only_the_privilege_guard() {
        let handler = Arc::new(RecordAndAllow::default());
        let ctx = bypass().with_approval_handler(Arc::clone(&handler) as Arc<_>);
        let decision = authorize_bash(&ctx, "sudo id").await;
        assert!(matches!(decision, PermissionDecision::Allow));
        assert_eq!(std::mem::take(&mut *handler.0.lock().unwrap()).len(), 1);

        let decision = authorize_bash(&ctx, "sudo rm -rf /").await;
        assert!(matches!(decision, PermissionDecision::Allow));
        let prompts = handler.0.lock().unwrap();
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        assert!(prompts[0].starts_with("destructive command"), "{prompts:?}");
        assert!(
            prompts[1].starts_with("privilege escalation"),
            "{prompts:?}"
        );
    }

    #[tokio::test]
    async fn without_default_guards_turns_off_the_privilege_guard() {
        let decision = authorize_bash(&bypass().without_default_guards(), "sudo id").await;
        assert!(matches!(decision, PermissionDecision::Allow));
    }

    #[tokio::test]
    async fn the_opt_out_keeps_the_destructive_guards_in_each_copy() {
        let ctx = bypass_with_the_opt_out();
        for ctx in [ctx.handoff_child(), ctx.subagent_child(), ctx] {
            let decision = authorize_bash(&ctx, "sudo id").await;
            assert!(matches!(decision, PermissionDecision::Allow));
            let decision = authorize_bash(&ctx, "rm -rf /").await;
            assert!(matches!(decision, PermissionDecision::Deny { .. }));

            let tool_ctx = ctx.to_tool_context();
            assert!(!tool_ctx.default_guards);
            let hit = |line: &str| {
                let args = serde_json::json!({ "command": line });
                tool_ctx
                    .guard_rules()
                    .iter()
                    .any(|g| g.matches("Bash", &args))
            };
            assert!(!hit("sudo id"));
            assert!(hit("rm -rf /"));
        }
    }

    #[test]
    fn subagent_child_shares_state_fresh_actions_increments_depth() {
        use serde_json::json;
        let ctx: RunContext<()> = RunContext::new(
            Arc::new(()),
            Arc::new(MemorySession::new()) as Arc<dyn Session>,
            HookRegistry::new(),
            TracerHandle::default(),
            CancellationToken::new(),
        );
        ctx.state().set("k", "v");
        ctx.actions().escalate();

        let child = ctx.subagent_child();
        assert_eq!(child.agent_depth(), 1);
        assert_eq!(child.state().get("k"), Some(json!("v")), "state is shared");
        assert!(!child.actions().is_escalated(), "actions slot is fresh");

        child.state().set("k2", "v2");
        assert_eq!(ctx.state().get("k2"), Some(json!("v2")), "shared store");

        use crate::AgentError;
        child.failure_handle().set(AgentError::MaxTurnsExceeded(1));
        assert!(ctx.failure_handle().take().is_none(), "fresh failure slot");
    }

    #[test]
    fn ephemeral_matches_new_defaults() {
        let ctx: RunContext<()> = RunContext::ephemeral(());
        assert_eq!(ctx.agent_depth(), 0);
        assert_eq!(ctx.permission_mode(), crate::PermissionMode::Default);
        assert!(ctx.default_guards());
        assert!(ctx.redact_output());
        assert!(ctx.run_config().is_none());
        assert!(ctx.hooks().is_empty());
        assert!(ctx.deny_rules().is_empty());
        assert!(ctx.allow_rules().is_empty());
    }

    #[test]
    fn ephemeral_shared_keeps_inner_ctx_type() {
        struct Marker;
        let ctx: RunContext<Marker> = RunContext::ephemeral_shared(Arc::new(Marker));
        // Compile-time proof that Ctx == Marker, not Arc<Marker>: user_ctx()
        // returns &Arc<Marker>, so .as_ref() yields &Marker.
        let _inner: &Marker = ctx.user_ctx().as_ref();
    }

    #[test]
    fn with_session_swaps_handle() {
        let session: Arc<dyn Session> = Arc::new(MemorySession::new());
        let ctx: RunContext<()> = RunContext::ephemeral(()).with_session(Arc::clone(&session));
        assert!(Arc::ptr_eq(ctx.session(), &session));
    }

    #[test]
    fn with_hooks_installs_registry() {
        struct NoopHook;
        #[async_trait::async_trait]
        impl crate::Hook<()> for NoopHook {
            async fn on_event(
                &self,
                _ctx: &RunContext<()>,
                _event: &crate::HookEvent,
            ) -> crate::HookDecision {
                crate::HookDecision::Allow
            }
        }
        let mut registry = HookRegistry::<()>::new();
        registry.push(Arc::new(NoopHook));
        let ctx: RunContext<()> = RunContext::ephemeral(()).with_hooks(registry);
        assert!(!ctx.hooks().is_empty());
    }

    #[test]
    fn with_tracer_round_trips() {
        let ctx: RunContext<()> = RunContext::ephemeral(())
            .with_tracer(TracerHandle::builder().with_session_id("sess-1").build());
        assert_eq!(ctx.tracer().session_id(), Some("sess-1"));
    }

    #[test]
    fn with_cancel_token_cancels() {
        let token = CancellationToken::new();
        let ctx: RunContext<()> = RunContext::ephemeral(()).with_cancel(token.clone());
        assert!(!ctx.cancel().is_cancelled());
        token.cancel();
        assert!(ctx.cancel().is_cancelled());
    }
}

/// Re-export of [`tokio_util::sync::CancellationToken`] so downstream
/// crates need not depend on `tokio-util` directly.
pub use tokio_util::sync::CancellationToken;

/// Registry of hooks active for one run.
///
/// Today the surface is intentionally minimal — just `new`, `push`,
/// `iter`, and `is_empty`. The agent-loop ticket grows this when it
/// needs per-event filtering.
pub struct HookRegistry<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    hooks: Vec<Arc<dyn Hook<Ctx>>>,
}

impl<Ctx> HookRegistry<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    /// Construct an empty registry.
    pub fn new() -> Self {
        Self { hooks: Vec::new() }
    }

    /// Register a hook.
    pub fn push(&mut self, hook: Arc<dyn Hook<Ctx>>) {
        self.hooks.push(hook);
    }

    /// Iterate over registered hooks in registration order.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Hook<Ctx>>> {
        self.hooks.iter()
    }

    /// `true` if no hooks are registered.
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }
}

impl<Ctx> Default for HookRegistry<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<Ctx> Clone for HookRegistry<Ctx>
where
    Ctx: Send + Sync + 'static,
{
    fn clone(&self) -> Self {
        Self {
            hooks: self.hooks.clone(),
        }
    }
}

/// Carrier for per-run trace-level attributes (Langfuse `session.id` /
/// `user.id` / `tags`) that the agent loop stamps onto the run and turn
/// spans. Construct an empty handle with [`TracerHandle::default`] or a
/// populated one via [`TracerHandle::builder`].
#[derive(Debug, Clone, Default)]
pub struct TracerHandle {
    session_id: Option<String>,
    user_id: Option<String>,
    tags: Vec<String>,
}

impl TracerHandle {
    /// Start building a populated handle.
    pub fn builder() -> TracerHandleBuilder {
        TracerHandleBuilder::default()
    }

    /// Langfuse session id, if set.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// Langfuse user id, if set.
    pub fn user_id(&self) -> Option<&str> {
        self.user_id.as_deref()
    }

    /// Langfuse trace tags (possibly empty).
    pub fn tags(&self) -> &[String] {
        &self.tags
    }
}

/// Consuming builder for [`TracerHandle`].
#[derive(Debug, Default)]
pub struct TracerHandleBuilder {
    session_id: Option<String>,
    user_id: Option<String>,
    tags: Vec<String>,
}

impl TracerHandleBuilder {
    /// Set the Langfuse session id.
    pub fn with_session_id(mut self, id: impl Into<String>) -> Self {
        self.session_id = Some(id.into());
        self
    }

    /// Set the Langfuse user id.
    pub fn with_user_id(mut self, id: impl Into<String>) -> Self {
        self.user_id = Some(id.into());
        self
    }

    /// Append one Langfuse trace tag.
    pub fn with_tag(mut self, tag: impl Into<String>) -> Self {
        self.tags.push(tag.into());
        self
    }

    /// Finish building the [`TracerHandle`].
    pub fn build(self) -> TracerHandle {
        TracerHandle {
            session_id: self.session_id,
            user_id: self.user_id,
            tags: self.tags,
        }
    }
}
