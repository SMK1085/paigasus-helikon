//! Permission layer: gate tool calls via deny rules → permission mode →
//! `canUseTool` policy. See the *Permissions, Guardrails & Hooks* concept page.

use async_trait::async_trait;

use crate::RunContext;

/// How permission mode governs tool calls.
///
/// Transitions are **tighten-only**, enforced by
/// [`RunContext::with_permission_mode`]: `Bypass` never loosens (it may only
/// tighten to `DontAsk`), and `DontAsk` is terminal. Both propagate to
/// subagents — a typed enum, not a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum PermissionMode {
    /// Defer to the policy (ask for unfamiliar tools); permissive when no policy.
    #[default]
    Default,
    /// Auto-approve tools with a [`crate::ToolEffect::Write`] effect; all other
    /// tools still reach the policy.
    AcceptEdits,
    /// Read-only: deny any tool whose [`crate::ToolEffect`] is not `ReadOnly`.
    Plan,
    /// Dangerous: allow all (deny rules still apply). Propagates; sticky.
    Bypass,
    /// Locked-down headless inverse of `Bypass`: deny-by-default. The policy
    /// (`canUseTool`) is never invoked; only an [`crate::AllowRule`] (after
    /// the deny+guard steps) can permit a call. Sticky and terminal — once set
    /// it cannot be loosened.
    DontAsk,
}

/// The outcome of a [`PermissionPolicy::check`] (or the resolved decision).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum PermissionDecision {
    /// Run the call unchanged.
    Allow,
    /// Block the call; the reason is surfaced to the model as a tool result.
    Deny {
        /// Human-readable denial reason.
        reason: String,
    },
    /// Ask a human (resolved via [`ApprovalHandler`]; default Deny).
    AskUser {
        /// Prompt shown to the approver.
        prompt: String,
    },
    /// Replace the call's arguments before execution (sanitize).
    ///
    /// Must be idempotent: a deferred call is re-checked on resume, and a
    /// `Replace` with different args then denies it.
    Replace {
        /// Replacement JSON arguments.
        args: serde_json::Value,
    },
    /// Defer the call to a later run; see `RunContext::with_deferred_tool_calls`.
    Defer {
        /// Prompt shown to the approver when the host resolves the call.
        prompt: String,
    },
}

/// Authorizes a tool call. The decision pipeline runs
/// `deny rules › guard rules › allow rules › mode › this policy` (see
/// `control.rs`).
#[async_trait]
pub trait PermissionPolicy<Ctx>: Send + Sync
where
    Ctx: Send + Sync + 'static,
{
    /// Decide whether `tool` may run with `args`.
    async fn check(
        &self,
        ctx: &RunContext<Ctx>,
        tool: &str,
        args: &serde_json::Value,
    ) -> PermissionDecision;
}

/// How a [`DenyRule`] matches a call.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Matcher {
    /// Exact tool name.
    Tool(String),
    /// Any Bash sub-command whose resolved program equals this. Tool-scoped to
    /// the `Bash` tool.
    BashProgram(String),
    /// `Read` tool whose `path` arg matches this glob.
    ReadPath(crate::path_match::PathGlob),
    /// `Edit`/`Write` tool whose `path` arg matches this glob.
    EditPath(crate::path_match::PathGlob),
}

/// A first-class deny rule, evaluated **before** mode — so it overrides even
/// [`PermissionMode::Bypass`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DenyRule {
    matcher: Matcher,
}

impl DenyRule {
    /// Deny a tool by its exact name.
    pub fn tool(name: impl Into<String>) -> Self {
        Self {
            matcher: Matcher::Tool(name.into()),
        }
    }

    /// Deny a Bash call whose compound command contains a sub-command whose
    /// resolved program equals `program` (operator-, wrapper-, and
    /// `bash -c`-aware). The rule also matches a wrapper that the parser removed,
    /// so a rule for `env` blocks `env FOO=1 make`. A segment with only a wrapper
    /// has the wrapper as its program. The text after `&>file` is also read as a
    /// command, because dash runs it. So a rule for `rm` matches `which &>file rm`.
    /// Only matches the `Bash` tool.
    pub fn bash_command(program: impl Into<String>) -> Self {
        Self {
            matcher: Matcher::BashProgram(program.into()),
        }
    }

    /// Deny a `Read` whose `path` arg matches `pattern` (gitignore-style glob:
    /// no `/` matches at any depth, a `/` anchors to the path root,
    /// case-insensitive). Scoped to the `Read` tool only — does **not** match
    /// `Edit`/`Write`. Lexical and **advisory** — not a sandbox.
    pub fn read(pattern: impl Into<String>) -> Self {
        Self {
            matcher: Matcher::ReadPath(crate::path_match::PathGlob::new(pattern)),
        }
    }

    /// Deny an `Edit`/`Write` whose `path` arg matches `pattern`.
    pub fn edit(pattern: impl Into<String>) -> Self {
        Self {
            matcher: Matcher::EditPath(crate::path_match::PathGlob::new(pattern)),
        }
    }

    /// `true` if this rule denies `tool` invoked with `args`.
    pub fn matches(&self, tool: &str, args: &serde_json::Value) -> bool {
        match &self.matcher {
            Matcher::Tool(name) => name == tool,
            Matcher::BashProgram(program) => {
                if tool != "Bash" {
                    return false;
                }
                let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
                    return false;
                };
                crate::command_match::command_names(command)
                    .iter()
                    .any(|name| name == program)
            }
            Matcher::ReadPath(glob) => path_arg_matches(tool, args, PathKind::Read, glob),
            Matcher::EditPath(glob) => path_arg_matches(tool, args, PathKind::Edit, glob),
        }
    }
}

/// Which tool family a path-rule applies to.
#[derive(Clone, Copy)]
enum PathKind {
    Read,
    Edit,
}

/// `true` if `tool` is in `kind`'s family and its `path` arg matches `glob`.
/// `Read` → tool `"Read"`; `Edit` → tools `"Edit"` and `"Write"`.
fn path_arg_matches(
    tool: &str,
    args: &serde_json::Value,
    kind: PathKind,
    glob: &crate::path_match::PathGlob,
) -> bool {
    let applies = match kind {
        PathKind::Read => tool == "Read",
        PathKind::Edit => tool == "Edit" || tool == "Write",
    };
    if !applies {
        return false;
    }
    args.get("path")
        .and_then(|v| v.as_str())
        .map(|p| glob.matches_path(p))
        .unwrap_or(false)
}

/// How an [`AllowRule`] matches a call.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AllowMatcher {
    /// Exact tool name.
    Tool(String),
    /// Bash call where **every** sub-command's program equals this (fail-closed).
    BashProgram(String),
    /// `Read` tool whose `path` arg matches this glob.
    ReadPath(crate::path_match::PathGlob),
    /// `Edit`/`Write` tool whose `path` arg matches this glob.
    EditPath(crate::path_match::PathGlob),
}

/// A positive permission rule: a **global, all-modes, per-tool/per-command
/// pre-approval**. When an allow rule matches, the call is allowed in *every*
/// mode and `canUseTool` is **not** consulted for it (the deny and guard steps
/// still run first). Prefer [`AllowRule::bash_command`] over
/// `AllowRule::tool("Bash")` so a single allowed program does not disable all
/// Bash policy checks. Evaluated after deny + guard, before mode (see
/// `control.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowRule {
    matcher: AllowMatcher,
}

impl AllowRule {
    /// Allow a tool by its exact name.
    pub fn tool(name: impl Into<String>) -> Self {
        Self {
            matcher: AllowMatcher::Tool(name.into()),
        }
    }

    /// Allow a Bash call **only when every** resolved sub-command's program
    /// equals `program` (operator-, wrapper-, `bash -c`-aware). A compound
    /// command with any other program does not match (fail-closed). Only the
    /// `Bash` tool. v1 does not compose multiple `bash_command` allows across a
    /// single compound command. A rule for a wrapper name, such as `sudo`, matches
    /// nothing. A rule for `rm` also allows `sudo rm x`. The text after `&>file` is
    /// also read as a command, because dash runs it. So a rule for `ls` matches
    /// `ls dir &>file` but not `ls &>file dir`.
    pub fn bash_command(program: impl Into<String>) -> Self {
        Self {
            matcher: AllowMatcher::BashProgram(program.into()),
        }
    }

    /// Allow a `Read` whose `path` arg matches `pattern` (same gitignore-style
    /// glob semantics as [`DenyRule::read`]). Scoped to the `Read` tool only —
    /// does **not** match `Edit`/`Write`. Advisory, not a sandbox.
    pub fn read(pattern: impl Into<String>) -> Self {
        Self {
            matcher: AllowMatcher::ReadPath(crate::path_match::PathGlob::new(pattern)),
        }
    }

    /// Allow an `Edit`/`Write` whose `path` arg matches `pattern`.
    pub fn edit(pattern: impl Into<String>) -> Self {
        Self {
            matcher: AllowMatcher::EditPath(crate::path_match::PathGlob::new(pattern)),
        }
    }

    /// `true` if this rule allows `tool` invoked with `args`.
    pub fn matches(&self, tool: &str, args: &serde_json::Value) -> bool {
        match &self.matcher {
            AllowMatcher::Tool(name) => name == tool,
            AllowMatcher::BashProgram(program) => {
                if tool != "Bash" {
                    return false;
                }
                let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
                    return false;
                };
                // A rule for a wrapper matches nothing. Else a rule for `sudo`
                // would allow `sudo -s`, a root shell, in every mode.
                if crate::command_match::is_wrapper(program) {
                    return false;
                }
                let subs = crate::command_match::resolve_all(command);
                !subs.is_empty() && subs.iter().all(|c| &c.program == program)
            }
            AllowMatcher::ReadPath(glob) => path_arg_matches(tool, args, PathKind::Read, glob),
            AllowMatcher::EditPath(glob) => path_arg_matches(tool, args, PathKind::Edit, glob),
        }
    }
}

/// Resolves a [`PermissionDecision::AskUser`] when the driver cannot decide
/// inline. Non-generic — it needs no `Ctx`.
#[async_trait]
pub trait ApprovalHandler: Send + Sync {
    /// Decide an `AskUser` prompt. Returns a narrowed [`ApprovalOutcome`]
    /// (cannot recursively ask).
    ///
    /// One tool call can produce more than one `decide` call (one per ask
    /// point). A handler that returns [`ApprovalOutcome::Defer`] gives a deny
    /// in every context where deferred tool calls are off; the handler cannot
    /// see that flag.
    async fn decide(&self, tool: &str, prompt: &str, args: &serde_json::Value) -> ApprovalOutcome;
}

/// The narrowed decision an [`ApprovalHandler`] may return.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ApprovalOutcome {
    /// Allow the call.
    Allow,
    /// Deny the call with a reason.
    Deny {
        /// Human-readable denial reason.
        reason: String,
    },
    /// Defer the call to a later run.
    Defer,
}

/// The action a tripped [`GuardRule`] takes. Evaluated **before** mode, so it
/// overrides even [`PermissionMode::Bypass`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GuardAction {
    /// Hard-deny with a reason.
    Deny {
        /// Human-readable denial reason.
        reason: String,
    },
    /// Ask a human via the [`ApprovalHandler`] (default Deny when none).
    Ask {
        /// Prompt shown to the approver.
        prompt: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GuardMatcher {
    /// `rm` with recursive+force flags targeting `/` or `~` (literal).
    RmRecursiveRootOrHome,
    /// A write whose target resolves under a protected prefix (Bash redirects,
    /// `tee`/`dd`, or the Write/Edit `path` arg). Honors the device-node allowlist.
    ProtectedPathWrite,
    /// A write whose target has a `.git`/`.ssh` path component or a `.env`(`.env.*`)
    /// final component (Bash redirects, `tee`/`dd`, or the Write/Edit `path` arg).
    ProtectedDotPathWrite,
}

/// A pre-mode safety rule. Like [`DenyRule`] it runs before permission mode and
/// beats `Bypass`, but it may **ask** a human instead of hard-denying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardRule {
    matcher: GuardMatcher,
    action: GuardAction,
}

/// Protected path prefixes. A write resolving under any of these trips
/// [`GuardMatcher::ProtectedPathWrite`].
const PROTECTED_PREFIXES: &[&str] = &["/etc", "/usr", "/bin", "/sbin", "/sys", "/boot", "/dev"];

/// Device nodes that are safe write targets despite the `/dev` prefix. Checked
/// before the protected-prefix rule so `cmd > /dev/null` is never denied.
const DEVICE_ALLOWLIST: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/tty",
    "/dev/random",
    "/dev/urandom",
];

impl GuardRule {
    /// The action this rule takes when it matches.
    pub fn action(&self) -> &GuardAction {
        &self.action
    }

    /// `true` if this guard trips for `tool` invoked with `args`.
    pub fn matches(&self, tool: &str, args: &serde_json::Value) -> bool {
        match &self.matcher {
            GuardMatcher::RmRecursiveRootOrHome => {
                let Some(cmd) = bash_command_str(tool, args) else {
                    return false;
                };
                crate::command_match::resolve_all_for_guard(cmd)
                    .iter()
                    .any(is_rm_rf_root_or_home)
            }
            GuardMatcher::ProtectedPathWrite => protected_path_write(tool, args),
            GuardMatcher::ProtectedDotPathWrite => protected_dotpath_write(tool, args),
        }
    }

    /// A guard on protected VCS/secret path writes with a custom action.
    #[cfg(test)]
    pub(crate) fn dotpath_with_action(action: GuardAction) -> GuardRule {
        GuardRule {
            matcher: GuardMatcher::ProtectedDotPathWrite,
            action,
        }
    }

    /// The always-on destructive guard set: `rm -rf /`, `rm -rf ~`, and
    /// protected-path writes. All default to [`GuardAction::Ask`].
    pub fn destructive_defaults() -> Vec<GuardRule> {
        vec![
            GuardRule {
                matcher: GuardMatcher::RmRecursiveRootOrHome,
                action: GuardAction::Ask {
                    prompt: "destructive command: recursive force-remove of / or ~".to_owned(),
                },
            },
            GuardRule {
                matcher: GuardMatcher::ProtectedPathWrite,
                action: GuardAction::Ask {
                    prompt: "write to a protected system path".to_owned(),
                },
            },
            GuardRule {
                matcher: GuardMatcher::ProtectedDotPathWrite,
                action: GuardAction::Ask {
                    prompt: "write to a protected VCS/secret path (.git, .ssh, .env)".to_owned(),
                },
            },
        ]
    }
}

fn bash_command_str<'a>(tool: &str, args: &'a serde_json::Value) -> Option<&'a str> {
    if tool != "Bash" {
        return None;
    }
    args.get("command").and_then(|v| v.as_str())
}

fn is_rm_rf_root_or_home(cmd: &crate::command_match::GuardCommand) -> bool {
    if cmd.command.program != "rm" {
        return false;
    }
    let mut recursive = false;
    let mut force = false;
    let mut targets: Vec<&str> = Vec::new();
    // Read the last candidate of each argument: the argument without its
    // trailing closers. Do not read the text before each inner closer: it would
    // report `rm -rf $(realpath ~)/.cache/x`. Read only the text before the
    // closer that ends this command, as in `(cd x; rm -rf /)2>&1`. An argument
    // of only closers has no candidate.
    let args = cmd.arg_candidates.iter().filter_map(|c| c.last());
    for a in args.chain(&cmd.enclosed_arg) {
        if a.starts_with("--") {
            match a.as_str() {
                "--recursive" => recursive = true,
                "--force" => force = true,
                _ => {}
            }
        } else if let Some(flags) = a.strip_prefix('-') {
            if flags.contains('r') || flags.contains('R') {
                recursive = true;
            }
            if flags.contains('f') {
                force = true;
            }
        } else {
            targets.push(a);
        }
    }
    recursive && force && targets.iter().any(|t| is_root_or_home(t))
}

fn is_root_or_home(target: &str) -> bool {
    matches!(target, "/" | "/*" | "~" | "~/" | "${HOME}" | "$HOME")
}

fn protected_path_write(tool: &str, args: &serde_json::Value) -> bool {
    if matches!(tool, "Write" | "Edit") {
        if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
            return is_protected_path(p);
        }
    }
    bash_writes_matching(tool, args, is_protected_path)
}

fn protected_dotpath_write(tool: &str, args: &serde_json::Value) -> bool {
    if matches!(tool, "Write" | "Edit") {
        if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
            if crate::path_match::is_protected_dotpath(p) {
                return true;
            }
        }
    }
    bash_writes_matching(tool, args, crate::path_match::is_protected_dotpath)
}

/// `true` if a Bash command writes a path that `is_protected` accepts. The
/// command writes with a redirect, with `tee`, or with `dd of=`. For `tee` and
/// `dd`, the check covers each candidate of each argument.
fn bash_writes_matching(
    tool: &str,
    args: &serde_json::Value,
    is_protected: fn(&str) -> bool,
) -> bool {
    use crate::command_match::RedirectOp;
    let Some(cmd) = bash_command_str(tool, args) else {
        return false;
    };
    for g in crate::command_match::resolve_all_for_guard(cmd) {
        for r in &g.command.redirects {
            if matches!(r.op, RedirectOp::Out | RedirectOp::Append) && is_protected(&r.target) {
                return true;
            }
        }
        let candidates = g.arg_candidates.iter().flatten();
        let writes = match g.command.program.as_str() {
            "tee" => candidates.into_iter().any(|a| is_protected(a)),
            "dd" => candidates
                .filter_map(|a| a.strip_prefix("of="))
                .any(is_protected),
            _ => false,
        };
        if writes {
            return true;
        }
    }
    false
}

fn is_protected_path(path: &str) -> bool {
    if DEVICE_ALLOWLIST.contains(&path) {
        return false;
    }
    if path == "/" {
        return true;
    }
    PROTECTED_PREFIXES
        .iter()
        .any(|p| path == *p || path.starts_with(&format!("{p}/")))
}

#[cfg(test)]
mod guard_tests {
    use super::*;
    use serde_json::json;

    fn matched(cmd: &str) -> bool {
        let bash = json!({ "command": cmd });
        GuardRule::destructive_defaults()
            .iter()
            .any(|g| g.matches("Bash", &bash))
    }

    #[test]
    fn continued_line_is_read_as_one_line() {
        for cmd in [
            "cd /x && \\\nrm -rf /",
            "echo x | \\\ntee /etc/passwd",
            "rm \\\n-rf /",
            "r\\\nm -rf /",
            "sudo \\\n  rm -rf /",
            "rm -rf \"/\\\n\"",
            "echo x >\\\n/etc/passwd",
            "bash -c 'cd x && \\\nrm -rf /'",
            "bash -c \"rm \\\n-rf /\"",
            "bash -c \"cd x && \\\\\nrm -rf /\"",
            "echo a # c\\\nrm -rf /",
            "# c\\\nrm -rf /",
            "rm -rf \\\n/",
            "cd x && \\\r\nrm -rf /",
            "echo a\\\\\nrm -rf /",
            "true &\\\n& rm -rf /",
            "echo a\\\n#b; rm -rf /",
            "bash -c \"cd x && \\\nrm -rf /\"",
            "rm -rf build \\\n  /",
            "echo a # c\\\\\nrm -rf /",
            "echo $(id -u)#1; echo x | tee \\\n  /etc/hosts",
            "v=${l%% #*}; rm -rf build \\\n  /",
            "git commit -m \"$(echo \"fix #12\")\"; rm -rf build \\\n  /",
        ] {
            assert!(matched(cmd), "should match: {cmd:?}");
        }
    }

    #[test]
    fn continued_line_without_a_dangerous_command_does_not_match() {
        for cmd in [
            "echo rm \\\n-rf /",
            "echo 'a\\\nrm -rf /'",
            "echo a \\\nrm -rf /",
            "bash -c \"echo a \\\nrm -rf /\"",
            "bash -c \"echo a # c\\\nrm -rf /\"",
            "make >/dev/null\\\n  2>&1",
            "cat <<'EOF' >x.sh\ncargo build \\\n  --release\nEOF",
        ] {
            assert!(!matched(cmd), "should not match: {cmd:?}");
        }
    }

    #[test]
    fn continued_line_known_limits() {
        // Here-document text is read as commands, so this matches without need.
        assert!(matched(
            "cat <<'EOF'\nRUN a \\\n  | \\\n  tee /etc/apt/x.list\nEOF"
        ));
        // A comment inside a substitution is not found, so the guard misses this.
        assert!(!matched(
            "bash -c \"$(cat <<'EOF'\n# c\\\nrm -rf /\nEOF\n)\""
        ));
    }

    #[test]
    fn clobber_and_ampersand_redirects_are_writes() {
        for cmd in [
            "echo x >|/etc/passwd",
            "echo x >| /etc/passwd",
            "echo x 1>|/etc/passwd",
            "echo x>|.env",
            ">|/etc/passwd",
            ">|.env",
            "FOO=1 >|/etc/passwd",
            "echo x >>|/etc/passwd",
            "echo x &>|/etc/passwd",
            "echo x >&/etc/passwd",
            "echo x >& /etc/passwd",
            "echo x 1>&/etc/passwd",
            "echo x >&\"/etc/passwd\"",
            "echo x >&.env",
            ">&/etc/passwd",
            ">&.env",
            "bash -c 'echo x >|/etc/passwd'",
            "bash -c 'echo x >&/etc/passwd'",
            "(echo x >&/etc/passwd)",
            "$(echo x >|.env)",
            "echo \\>& rm -rf /",
            "rm -rf /&>/dev/null",
            "rm&>f -rf /",
            "echo x | tee .env&>f",
            "tee >|log /etc/passwd",
            "rm >|log -rf /",
            ">|log rm -rf /",
            "</dev/null >/etc/passwd </x>|b",
            "echo x >\\\n|/etc/passwd",
        ] {
            assert!(matched(cmd), "command: {cmd:?}");
        }
    }

    /// dash has no `&>`. It runs the text after the target as a command.
    #[test]
    fn command_after_an_ampersand_redirect_matches() {
        for cmd in [
            "echo x &>f rm -rf /",
            "echo x &>>f rm -rf /",
            "echo x &>|f rm -rf /",
            "echo x&>f rm -rf /",
            "echo x &>f bash -c 'rm -rf /'",
            "bash -c 'echo x &>f rm -rf /'",
            "echo a &>f echo b &>g rm -rf /",
            "echo $(a &>f rm -rf /)",
            "bash -c 'echo x' &>f rm -rf /",
            "echo x &>log_$(date +%s) rm -rf /",
            "echo x &>f tee /etc/passwd",
            "echo x &\\\n>f rm -rf /",
        ] {
            assert!(matched(cmd), "command: {cmd:?}");
        }
    }

    /// In double quotes, the outer shell keeps a `\` before `>` or `/`.
    #[test]
    fn escaped_character_in_a_double_quoted_payload_matches() {
        let missed: Vec<&str> = [
            r#"bash -c "echo x \>|rm -rf /""#,
            r#"bash -c "echo \>& rm -rf /""#,
            r#"bash -c "rm -rf \/""#,
            r#"bash -c "rm -rf \"/\"""#,
        ]
        .into_iter()
        .filter(|cmd| !matched(cmd))
        .collect();
        assert!(missed.is_empty(), "missed: {missed:?}");
    }

    #[test]
    fn clobber_split_keeps_existing_matches() {
        for cmd in [
            "echo x >|/dev/null | tee /etc/passwd",
            "echo \\>|tee /etc/passwd",
            "echo \">\"|tee /etc/passwd",
            "|tee /etc/passwd",
            "rm &>f -rf /",
            "rm -rf / &>/dev/null",
            "tee &>f /etc/passwd",
            "echo x &>/etc/passwd",
        ] {
            assert!(matched(cmd), "command: {cmd:?}");
        }
    }

    #[test]
    fn descriptor_copies_and_safe_targets_do_not_match() {
        for cmd in [
            "cmd 2>&1",
            "cmd >&2",
            "cmd >&-",
            "cmd 2>&1-",
            ">&2",
            "(cmd >&2)",
            "`cmd >&2`",
            "cat $(cmd 2>&1)/.git/config",
            "echo x >|/dev/null",
            ">|/dev/null",
            "echo x >&/dev/null",
            ">&/dev/null",
            "(cmd >&/dev/null)",
            "echo x >|out.txt",
            "echo x >&out.txt",
            "echo x >&$fd",
            "make &>/dev/null",
            "echo $(a &>/dev/null) rm -rf /",
            "echo `a &>/dev/null` rm -rf /",
            "echo \"x &>f rm -rf /\"",
            "echo \\&\\>f rm -rf /",
        ] {
            assert!(!matched(cmd), "must not match: {cmd:?}");
        }
    }

    /// The shell runs only `echo` here. It writes a file with the name `rm`.
    #[test]
    fn a_clobber_target_is_not_a_command() {
        assert!(!matched("echo x >|rm -rf /"));
    }

    /// These commands write no protected path. They are known limits.
    #[test]
    fn clobber_known_unneeded_matches() {
        for cmd in [
            "cat <<EOF\nA -->|.env| B\nEOF",
            "cat <<EOF\n<br>|/etc/x\nEOF",
            "cat $(cmd >&/dev/null)/x",
        ] {
            assert!(matched(cmd), "command: {cmd:?}");
        }
    }

    /// The shell does the dangerous part here, and the guard misses it.
    #[test]
    fn clobber_known_missed() {
        for cmd in [
            "rm -rf ~/`ls >|f`",
            "zsh -c 'ls <->|tee /etc/passwd'",
            "</dev/null >/etc/passwd A=${x%</x>;*}",
            "</dev/null >/etc/passwd >|b A=${x%</x>;*}",
            "echo x >|>( tee /etc/passwd)",
            "echo x &>${A#(}f rm -rf /",
            "echo x &>f rm ${A%)} -rf /",
            "echo `a | b` &>f rm `x` -rf /",
        ] {
            assert!(!matched(cmd), "command: {cmd:?}");
        }
    }

    #[test]
    fn redirect_without_a_command_word_is_a_write() {
        for cmd in [
            ">/etc/passwd",
            "> /etc/passwd",
            "FOO=1 >/etc/passwd",
            "ls; >/etc/passwd",
            ">.env",
            "FOO=1 >.git/config",
            ">>/etc/passwd",
            "&>/etc/passwd",
            "2>/etc/passwd",
            "sudo >/etc/passwd",
            "sudo -u root >/etc/passwd",
            "echo x | >/etc/passwd",
            "bash -c '>/etc/passwd'",
            ">/dev/null >/etc/passwd",
            "env >.env",
            "A=$(date >/etc/passwd)",
            "</dev/null >/etc/passwd",
            "</dev/null >/etc/passwd >\"\"",
            ">/etc/passwd <<EOF",
            "\"\" >/etc/passwd",
            "</dev/null >/etc/passwd A=${x%>;*}",
            "</dev/null >/etc/passwd >\r",
            "</dev/null >/etc/passwd env -u # >",
            "</dev/null >/etc/passwd >|b",
            "</dev/null >/etc/passwd </dev/null >|b",
            "</dev/null >/etc/passwd </dev/null >\r",
            "</dev/null >/etc/passwd </dev/null env -u # >",
            "</dev/null >/etc/passwd A=\"</\" >|b",
            "echo x >/etc/passwd", // matched before this change also
        ] {
            assert!(matched(cmd), "command: {cmd}");
        }
    }

    #[test]
    fn safe_redirect_without_a_command_word_does_not_match() {
        for cmd in [
            ">/dev/null",
            "FOO=1 2>/dev/null",
            "ls; >/dev/null",
            ">out.txt",
            "</etc/passwd",
            ">&2",
            "FOO=1",
            "sudo",
            "A=$(cmd 2>/dev/null)",
            "cat <<EOF\n<string>/usr/bin/python3</string>\nEOF",
            "cat <<EOF\n  <string>/usr/bin/python3</string>\r\nEOF",
            "cat <<EOF\n<a href=\"/etc/x\">/etc/x</a>\nEOF",
        ] {
            assert!(!matched(cmd), "must not match: {cmd}");
        }
    }

    /// These commands write no protected path. They are known limits.
    #[test]
    fn redirect_without_a_command_word_known_unneeded_matches() {
        for cmd in [
            "JOBS=${JOBS:-$(nproc 2>/dev/null)}",
            "A=$(cmd 2>/dev/null)/src",
            "cat <<EOF\n> .env\nEOF",
            "cat <<EOF\n<br>/etc/x<br>\nEOF",
        ] {
            assert!(matched(cmd), "command: {cmd}");
        }
    }

    #[test]
    fn wrapper_without_a_program_is_checked_for_writes() {
        assert!(matched("sudo >/etc/passwd"));
        assert!(matched("env >.env"));
        assert!(!matched("env >/dev/null"));
        assert!(!matched("sudo -s"));
    }

    #[test]
    fn matches_rm_rf_root_and_home() {
        assert!(matched("rm -rf /"));
        assert!(matched("rm -rf ~"));
        assert!(matched("rm -fr /"));
        assert!(matched("sudo rm -rf /"));
        assert!(matched("bash -c 'rm -rf /'"));
        assert!(matched("rm -rf / tmp")); // spacing bug
    }

    #[test]
    fn rm_guard_finds_root_and_home_before_a_closer() {
        for cmd in [
            "(cd x; rm -rf /)",
            "(cd x && rm -rf ~)",
            "$(true; rm -rf /)",
            "`true; rm -rf ~`",
            "(cd x; rm / -r --force)",
            "(cd x; rm -rf / )",
        ] {
            assert!(matched(cmd), "command: {cmd}");
        }
    }

    #[test]
    fn rm_guard_finds_the_target_when_text_is_joined_to_the_closer() {
        for cmd in [
            "(cd x; rm -rf /)2>&1",
            "(cd x; rm -rf ~)2>/dev/null",
            "(cd x; rm / -r --force)2>&1",
            "(cd x; rm -rf $(echo a) /)2>&1",
            "(a; (cd x; rm -rf /))2>&1",
            "echo $(true; rm -rf /)done",
            "echo `true; rm -rf ~`.",
            "echo `true; rm -rf ~`/`date`",
            "(cd x; rm -rf $(ls 2>/dev/null) /)2>&1",
            "(cd x; rm -rf $(cat < list) /)2>&1",
            "(cd x; rm -rf `ls 2>/dev/null` /)2>&1",
        ] {
            assert!(matched(cmd), "command: {cmd}");
        }
    }

    #[test]
    fn rm_guard_does_not_read_text_before_an_inner_closer() {
        for cmd in [
            "(cd x; rm -rf ./build)",
            "(cd x; rm -rf ./build )",
            "rm -rf \"/)\"",
            "rm -rf $(realpath ~)/.cache/x",
            "rm -rf ~/`basename $PWD`",
            // Known limit: `rm` is the first command in the subshell, so the
            // guard does not read its arguments.
            "(rm -rf /)",
            "(cd x; rm -rf \"/)2\")",
            "(cd x; rm -rf $(realpath ~)/.cache/x)2>&1",
            "rm -rf $(echo $HOME)/build",
            "rm -rf ~/`git rev-parse --short HEAD 2>/dev/null`",
            "rm -rf /`readlink foo 2>/dev/null`",
            "rm -rf ~/`cat < name.txt`",
            "rm -rf ~/`ls 2>&1`",
        ] {
            assert!(!matched(cmd), "command: {cmd}");
        }
    }

    #[test]
    fn ignores_safe_rm() {
        assert!(!matched("rm -rf ./build"));
        assert!(!matched("rm file.txt"));
    }

    #[test]
    fn matches_protected_path_write_but_allows_dev_null() {
        assert!(matched("echo x > /etc/passwd"));
        assert!(matched("echo x >/etc/passwd"));
        assert!(matched("tee /etc/hosts"));
        assert!(!matched("echo x > /dev/null"));
        assert!(!matched("cmd 2> /dev/null"));
    }

    /// Real writes that the guard matched before SMA-964. They must stay matched.
    #[test]
    fn redirect_closer_keeps_existing_matches() {
        for cmd in [
            "$(echo x > /etc/passwd)",
            "echo x | tee $(git rev-parse --show-toplevel 2>/dev/null)/.git/config",
            "echo x > $(git rev-parse --show-cdup 2>/dev/null).git/hooks/pre-commit",
            "echo x > $(true 2>/dev/null)/etc/passwd",
            "(echo x > $(git rev-parse --show-toplevel 2>/dev/null)/.env)",
            "echo x > $(echo /etc 2>/dev/null)/passwd",
            "echo x > /dev/tty`printf S0`",
            "echo x > `pwd`/.git/`date +%s`",
            r"echo x > /dev/null\)",
            "(echo x > /etc/ü)",
        ] {
            assert!(matched(cmd), "must match: {cmd}");
        }
    }

    #[test]
    fn redirect_closer_finds_hidden_protected_target() {
        for cmd in ["echo $(cat x > /etc)", "(echo x > .env)"] {
            assert!(matched(cmd), "must match: {cmd}");
        }
    }

    #[test]
    fn redirect_to_dev_null_in_substitution_is_not_a_protected_write() {
        for cmd in [
            "ls $(find . 2>/dev/null)",
            "(find . 2>/dev/null)",
            "ls `find . 2>/dev/null`",
            "ls $(find . 2>/dev/null )",
            "find . 2>/dev/null",
            "diff <(sort a 2>/dev/null) <(sort b 2>/dev/null)",
            "bash -c 'ls $(find . 2>/dev/null)'",
            "echo x > \"/etc)\"",
        ] {
            assert!(!matched(cmd), "must not match: {cmd}");
        }
    }

    #[test]
    fn argument_closer_finds_hidden_protected_target() {
        for cmd in [
            "(echo x | tee .env)",
            "$(echo x | tee /etc)",
            "`echo x | tee .env`",
            "(echo x | dd of=.env)",
            "$(echo x | dd of=/etc)",
            "echo x | dd of=/tmp/a of=/etc/passwd",
            "echo x | dd of=/tmp/a of=.env",
            "bash -c '(echo x | tee .env)'",
            "echo x | tee $(echo /etc)/passwd",
            "(echo x | tee .env)>/dev/null",
            "(echo x | sudo -u root tee -a .env)",
            "$(a $(echo x | tee .env))",
        ] {
            assert!(matched(cmd), "must match: {cmd}");
        }
    }

    #[test]
    fn safe_device_argument_in_substitution_is_not_a_protected_write() {
        for cmd in [
            "$(echo x | tee /dev/null)",
            "(echo x | tee /dev/null)",
            "`echo x | tee /dev/null`",
            "$(echo x | dd of=/dev/null)",
            "(echo x | dd of=/dev/null)",
            "`echo x | dd of=/dev/null`",
        ] {
            assert!(!matched(cmd), "must not match: {cmd}");
        }
    }

    /// Real writes that the guard matched before SMA-965. They must stay matched.
    #[test]
    fn argument_closer_keeps_existing_matches() {
        for cmd in [
            "echo x | tee $(echo /etc/passwd)",
            "echo x | tee $(dirname /etc/x)/passwd",
            "(echo x | tee $(echo /dev/null)/.git/config)",
            "echo x | tee \"/dev/null)\"",
            "echo x | dd of=\"/dev/null)\"",
            "echo x | dd of=/etc/x",
            "(echo x | tee /etc/ü)",
        ] {
            assert!(matched(cmd), "must match: {cmd}");
        }
    }

    #[test]
    fn quoted_or_escaped_closer_stays_in_the_argument() {
        for cmd in [
            "echo x | tee \"/etc)\"",
            r"echo x | tee /etc\)",
            "echo x | dd of=\"/etc)\"",
        ] {
            assert!(!matched(cmd), "must not match: {cmd}");
        }
    }

    #[test]
    fn protected_path_write_matches_write_tool_path_arg() {
        let g = GuardRule::destructive_defaults();
        let write = json!({ "path": "/etc/passwd", "content": "x" });
        assert!(g.iter().any(|r| r.matches("Write", &write)));
        let safe = json!({ "path": "./notes.txt", "content": "x" });
        assert!(!g.iter().any(|r| r.matches("Write", &safe)));
    }

    #[test]
    fn destructive_defaults_use_ask_action() {
        assert!(GuardRule::destructive_defaults()
            .iter()
            .all(|g| matches!(g.action(), GuardAction::Ask { .. })));
    }

    #[test]
    fn matches_protected_dotpath_write() {
        // Write/Edit tool path arg
        let g = GuardRule::destructive_defaults();
        assert!(g
            .iter()
            .any(|r| r.matches("Write", &json!({ "path": ".git/config", "content": "x" }))));
        assert!(g
            .iter()
            .any(|r| r.matches("Edit", &json!({ "path": "a/.ssh/known_hosts" }))));
        assert!(g
            .iter()
            .any(|r| r.matches("Write", &json!({ "path": ".env.local", "content": "x" }))));
        // bare repo / lookalikes do NOT trip
        assert!(!g
            .iter()
            .any(|r| r.matches("Write", &json!({ "path": "repo.git/HEAD", "content": "x" }))));
        assert!(!g
            .iter()
            .any(|r| r.matches("Write", &json!({ "path": ".gitignore", "content": "x" }))));
        // bash redirect into .git
        assert!(matched("echo x > .git/config"));
        assert!(matched("echo x | tee .ssh/authorized_keys"));
        assert!(!matched("echo x > notes.txt"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permission_mode_default_is_default_variant() {
        assert_eq!(PermissionMode::default(), PermissionMode::Default);
    }

    #[test]
    fn deny_rule_read_edit_path_variants() {
        let dr = DenyRule::read(".env");
        assert!(dr.matches("Read", &json!({ "path": "config/.env" })));
        assert!(!dr.matches("Read", &json!({ "path": "config/app.toml" })));
        assert!(!dr.matches("Edit", &json!({ "path": ".env" }))); // read-scoped

        let de = DenyRule::edit("src/**");
        assert!(de.matches("Edit", &json!({ "path": "src/a.rs" })));
        assert!(de.matches("Write", &json!({ "path": "src/a.rs" }))); // edit covers Write
        assert!(!de.matches("Read", &json!({ "path": "src/a.rs" })));
    }

    #[test]
    fn allow_rule_tool_and_path() {
        assert!(AllowRule::tool("WebSearch").matches("WebSearch", &json!({})));
        assert!(!AllowRule::tool("WebSearch").matches("Bash", &json!({})));

        assert!(AllowRule::read("src/**").matches("Read", &json!({ "path": "src/a.rs" })));
        assert!(AllowRule::edit("src/**").matches("Write", &json!({ "path": "src/a.rs" })));
        assert!(!AllowRule::edit("src/**").matches("Write", &json!({ "path": "etc/x" })));
        // read is scoped to Read — it does NOT cover Write/Edit
        assert!(!AllowRule::read("src/**").matches("Write", &json!({ "path": "src/a.rs" })));
        // a missing/non-string path arg matches nothing (no panic)
        assert!(!AllowRule::read("**").matches("Read", &json!({})));
        assert!(!DenyRule::read("**").matches("Read", &json!({})));
    }

    #[test]
    fn allow_rule_bash_command_requires_every_subcommand() {
        let rule = AllowRule::bash_command("git");
        assert!(rule.matches("Bash", &json!({ "command": "git status && git push" })));
        // a non-git sub-command means the allow rule does NOT fire (fail-closed)
        assert!(!rule.matches("Bash", &json!({ "command": "git status && rm -rf ." })));
        assert!(!rule.matches("Bash", &json!({ "command": "" })));
        assert!(!rule.matches("Other", &json!({ "command": "git status" })));
    }

    #[test]
    fn allow_rule_reads_the_program_name_not_the_closer() {
        let rule = AllowRule::bash_command("tee");
        assert!(rule.matches("Bash", &json!({ "command": "tee a" })));
        assert!(rule.matches("Bash", &json!({ "command": "tee a)" })));
        assert!(!rule.matches("Bash", &json!({ "command": "(tee a)" })));
    }

    #[test]
    fn program_rules_ignore_a_segment_without_a_program() {
        let allow = AllowRule::bash_command("ls");
        assert!(allow.matches("Bash", &json!({ "command": "ls; >out.txt" })));
        assert!(!allow.matches("Bash", &json!({ "command": ">out.txt" })));
        let deny = DenyRule::bash_command("");
        assert!(!deny.matches("Bash", &json!({ "command": ">out.txt" })));
    }

    #[test]
    fn deny_rule_matches_exact_tool_name_only() {
        let rule = DenyRule::tool("rm");
        assert!(rule.matches("rm", &json!({})));
        assert!(!rule.matches("ls", &json!({})));
        assert!(rule.matches("rm", &json!({"path": "/etc/passwd"})));
    }

    fn cmd(c: &str) -> serde_json::Value {
        json!({ "command": c })
    }

    #[test]
    fn program_rules_read_a_continued_line() {
        let echo = AllowRule::bash_command("echo");
        assert!(echo.matches("Bash", &cmd("echo a && \\\necho b")));
        assert!(!echo.matches("Bash", &cmd("echo a # c\\\nrm x")));
        assert!(!echo.matches("Bash", &cmd("echo a # c\\\\\nrm x")));
        let docker = AllowRule::bash_command("docker");
        assert!(docker.matches("Bash", &cmd("docker run \\\n  -v a:b \\\n  img")));
        let rm = DenyRule::bash_command("rm");
        assert!(rm.matches("Bash", &cmd("cd x && \\\nrm y")));
        assert!(rm.matches("Bash", &cmd("echo a # c\\\nrm y")));
    }

    #[test]
    fn program_rules_read_clobber_and_ampersand_redirects() {
        let echo = AllowRule::bash_command("echo");
        assert!(echo.matches("Bash", &cmd("echo x >|out.txt")));
        assert!(!echo.matches("Bash", &cmd("echo \\>& cat")));
        let rm = DenyRule::bash_command("rm");
        assert!(!rm.matches("Bash", &cmd("echo x >|rm")));
        assert!(rm.matches("Bash", &cmd(">|log rm x")));
        assert!(rm.matches("Bash", &cmd("rm&>f x")));
        assert!(rm.matches("Bash", &cmd(r#"bash -c "echo x \>|rm y""#)));
    }

    #[test]
    fn program_rules_read_the_command_after_an_ampersand_redirect() {
        let echo = AllowRule::bash_command("echo");
        for c in [
            "echo x &>f rm y",
            "echo x &>|f rm y",
            "echo x &>|f sudo -s",
            "echo id | sudo -s &>f echo x",
        ] {
            assert!(!echo.matches("Bash", &cmd(c)), "command: {c}");
        }
        assert!(DenyRule::bash_command("rm").matches("Bash", &cmd("echo x &>f rm y")));
        assert!(DenyRule::bash_command("sudo").matches("Bash", &cmd("echo x &>|f sudo -s")));
        assert!(DenyRule::bash_command("sudo").matches("Bash", &cmd("sudo -s &>f echo x")));
        assert!(AllowRule::bash_command("rm").matches("Bash", &cmd("sudo rm x &>f")));
        let make = AllowRule::bash_command("make");
        for c in [
            "make &>/dev/null",
            "make &> build_$(date +%s).log",
            "make &>/dev/null # quiet",
        ] {
            assert!(make.matches("Bash", &cmd(c)), "command: {c}");
        }
    }

    #[test]
    fn allow_rule_does_not_skip_a_wrapper_without_a_program() {
        let echo = AllowRule::bash_command("echo");
        assert!(!echo.matches("Bash", &cmd("echo 'id' | sudo -s")));
        assert!(!echo.matches("Bash", &cmd("echo a; env")));
        assert!(echo.matches("Bash", &cmd("echo a; FOO=1")));
        assert!(echo.matches("Bash", &cmd("echo a; >out.txt")));
        assert!(AllowRule::bash_command("rm").matches("Bash", &cmd("sudo rm x")));
    }

    #[test]
    fn allow_rule_for_a_wrapper_matches_nothing() {
        assert!(!AllowRule::bash_command("sudo").matches("Bash", &cmd("sudo -s")));
        assert!(!AllowRule::bash_command("env").matches("Bash", &cmd("env")));
    }

    #[test]
    fn deny_rule_matches_a_wrapper() {
        let sudo = DenyRule::bash_command("sudo");
        for c in [
            "sudo -s",
            "sudo rm x",
            "nohup sudo -s",
            "sudo sudo -s",
            "sudo env",
            "bash -c 'sudo -s'",
        ] {
            assert!(sudo.matches("Bash", &cmd(c)), "command: {c}");
        }
        for c in ["echo sudo", "echo 'sudo -s'", ">out.txt"] {
            assert!(!sudo.matches("Bash", &cmd(c)), "command: {c}");
        }
        assert!(!sudo.matches("Other", &cmd("sudo -s")));
        assert!(DenyRule::bash_command("rm").matches("Bash", &cmd("sudo rm x")));
        assert!(DenyRule::bash_command("env").matches("Bash", &cmd("env FOO=1 make")));
    }

    #[test]
    fn bash_command_matches_any_subcommand_program() {
        let rule = DenyRule::bash_command("rm");
        let args = json!({ "command": "echo ok && rm -rf ." });
        assert!(rule.matches("Bash", &args));
        let safe = json!({ "command": "echo ok && ls" });
        assert!(!rule.matches("Bash", &safe));
    }

    #[test]
    fn bash_command_is_tool_scoped() {
        let rule = DenyRule::bash_command("rm");
        // A non-Bash tool carrying a `command` field must not trip it.
        assert!(!rule.matches("Other", &json!({ "command": "rm -rf ." })));
    }

    #[test]
    fn bash_command_sees_through_sudo_and_bash_c() {
        let rule = DenyRule::bash_command("rm");
        assert!(rule.matches("Bash", &json!({ "command": "sudo rm -rf /" })));
        assert!(rule.matches("Bash", &json!({ "command": "bash -c 'rm -rf /'" })));
    }
}
