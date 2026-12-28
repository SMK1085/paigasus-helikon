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
    /// After a wrapper, a word can be an option value or the program. Then the
    /// rule matches if one possible program matches, so a rule for `rm` matches
    /// `sudo -h host rm x`. The rule also reads the command after a shell keyword,
    /// `!`, `{`, `(`, `$(`, a backtick, a `case` pattern and a function head, so a
    /// rule for `rm` matches `if rm x; then :; fi`, `(rm x)` and `f() { rm x; }`.
    /// The rule reads the text of each `$(…)`, backtick, `<(…)` and `>(…)` that a
    /// shell runs, at each position. So a rule for `env` matches `$(env)`,
    /// `echo "$(env)"` and `X=$(env)`, and a rule for `git` matches
    /// `X=$(git rev-parse HEAD)`. A substitution in single quotes, in a comment or in
    /// a here-document with a quoted delimiter is only text, so the rule does not read
    /// it there. But the rule reads the lines of a here-document as commands. So a line
    /// that starts with `$(` or a backtick still matches, also with a quoted delimiter.
    /// In a substitution in double quotes, the rule does not read these lines.
    /// `X=$(command -v docker)` does not match a rule for `docker`, but
    /// `X="$(timeout 5 command -v docker)"` matches it without need, as the same text
    /// does outside a substitution. A rule for `rm` does not match
    /// `X="$(command -v a &>f rm x)"`, although dash runs `rm` there. The rule does
    /// not read `${ rm x; }` of bash 5.3, `=(rm x)` of zsh, or the lines of a
    /// here-document for a shell in a substitution in double quotes, as in
    /// `"$(bash <<E … E)"`. It does not read the syntax of `cmd.exe`, so a rule for
    /// `del` does not match
    /// `echo ' & del x & '`. It compares the exact name, so a rule for `rm` does
    /// not match `/bin/rm`. It does not read the text of `eval` and `trap`, as in
    /// `trap 'rm x' EXIT`, or a command after a `{` directly after `))`, as in
    /// `for ((i=0;i<3;i++)) { rm x; }`. It also misses a command in some shell
    /// forms, such as `$(echo) rm x`, `$SUDO rm x` with an empty variable,
    /// `a[1 & 1]=x rm x` and `echo $'a\'b'; rm x`. These are known limits. The permissions page of the
    /// book has more of them. The rule can match without need: a rule for `rm`
    /// matches `env $(which docker) rm x` and `env $VARS rm x`, because the
    /// substitution or the variable can give an assignment. It matches
    /// `${x:-$(rm y)}` also when `x` has a value. It also matches
    /// `<&1 >&-echo rm x`, for which bash runs only `echo`. It also matches the
    /// body of a function that nobody calls, `((rm))`, `echo } then rm x` and a
    /// here-document line that starts with one of these forms. A `(` without its
    /// `)` in a comment or a here-document line can make it match a later `case`
    /// pattern `rm)` or a later line `rm)`. Only matches the `Bash` tool.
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
    /// `ls dir &>file` but not `ls &>file dir`. After a wrapper, a word can be an
    /// option value or the program. Then the rule matches only if all possible
    /// programs match. So a rule for `echo` matches `timeout 5s echo x`, but not
    /// `sudo -h host echo x`. A rule for `echo` does not match `sudo -s echo x` either.
    /// There, sudo runs a shell. The rule does not match a line that it cannot read
    /// with certainty. Examples are a line with a substitution, a heredoc, an
    /// arithmetic form, a `$'...'` string, a name-reading builtin, a nested
    /// shell payload, or a shell payload that the outer shell can expand, as in
    /// `bash -c "echo $X"`. The rule also does not match a line with a `zsh`,
    /// because zsh reads a startup file before its payload. It also does not
    /// match a line with an unsafe variable assignment, a program that runs a
    /// command from its arguments, an output redirect into `.git`, `sudo -s`,
    /// `unset` or a `/dev/tcp/` path. On Windows, it refuses more lines. See
    /// [`resolve_for_allow`](crate::command_match::resolve_for_allow). The call
    /// then goes to the permission mode.
    ///
    /// The rule is not a sandbox. It does not check other redirect targets, so a
    /// rule for `echo` matches `echo x > Makefile`. Treat a rule for `git` as a
    /// rule for any program, because `git` runs hooks and reads the repository
    /// configuration.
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
                let Some(subs) = crate::command_match::resolve_for_allow(command) else {
                    tracing::debug!(
                        target: "paigasus::core::permissions",
                        "bash allow rule skipped: the command has a form that the rule cannot read"
                    );
                    return false;
                };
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
    /// A Bash line that runs `sudo`, `doas`, `su`, `pkexec` or `run0`.
    PrivilegeEscalation,
}

/// A pre-mode safety rule. Like [`DenyRule`] it runs before permission mode and
/// beats `Bypass`, but it may **ask** a human instead of hard-denying.
///
/// The built-in guards are [`GuardRule::destructive_defaults`] and then
/// [`GuardRule::privilege_escalation_defaults`]. An approval clears only one
/// guard. So `sudo rm -rf /` asks two times, one time for each guard.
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
            GuardMatcher::PrivilegeEscalation => bash_command_str(tool, args)
                .is_some_and(crate::command_match::runs_privilege_escalation),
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
    ///
    /// The guards read the command after the same words as
    /// [`DenyRule::bash_command`], so they also match `if true; then rm -rf /; fi`
    /// and `$(rm -rf /)`. They read a substitution at each position, so they also
    /// match `echo "$(rm -rf /)"`. In a substitution in double quotes, they do not read
    /// a redirect of a segment with only `command -v`, as in
    /// `X="$(command -v docker > /etc/passwd)"`.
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

    /// The default guard for privilege escalation. It asks before a Bash line that
    /// runs `sudo`, `doas`, `su`, `pkexec` or `run0`.
    ///
    /// The guard compares base names without case, so it also matches
    /// `/usr/bin/sudo id`. On Windows, the base name also has no extension of a
    /// program file, so it matches `sudo.exe id`, `bash.exe -c 'sudo id'` and
    /// `C:\Windows\System32\sudo.exe id`. It reads the command after a
    /// wrapper (`timeout 5 sudo id`), in a shell command text (`bash -lc 'sudo
    /// id'`), after the descriptor of a `<&` (`<&0 sudo id`), and after `(`, `$(`,
    /// a backtick, `{`, `!`, `if`, `then`, `elif`, `else`, `while`, `until`, `do`,
    /// `exec`, `time` (also with `-p` and `--`), `coproc`, a `case` pattern and a
    /// function head. So it matches `$(sudo id)`, `case x in x) sudo id;; esac`
    /// and `f() { sudo id; }`. It also reads the text of each `$(…)`, backtick,
    /// `<(…)` and `>(…)` that a shell runs, at each position. So it matches
    /// `echo $(sudo id)`, `X="$(sudo id)"` and `>f $(sudo id)`. It does not read such a
    /// text in single quotes, in a comment or in a here-document with a quoted
    /// delimiter. But a here-document line that starts with `$(` or a backtick still
    /// matches, also with a quoted delimiter. In a substitution in double quotes, the
    /// guard does not read these lines. It does not match `command -v sudo`, which
    /// only looks for the program.
    ///
    /// The guard is not a sandbox. It does not read these forms:
    ///
    /// - `${ sudo id; }` of bash 5.3 and `=(sudo id)` of zsh;
    /// - the lines of a here-document for a shell in a substitution in double quotes
    ///   (`"$(bash <<E … E)"`);
    /// - `exec` with an option (`exec -a x sudo id`, `exec -c sudo id`);
    /// - `exec` or `time` after an assignment, a redirect or a wrapper
    ///   (`FOO=1 exec sudo id`, `>f exec sudo id`);
    /// - `time` as a path (`/usr/bin/time sudo id`);
    /// - a command after `eval`, `trap`, `builtin`, `xargs` or `find -exec`
    ///   (`builtin command sudo id`, `trap 'sudo id' EXIT`);
    /// - a command after `coproc N` when `if`, `while`, `until` or `case` follows
    ///   (`coproc N while sudo id; do :; done`);
    /// - a command after a `{` directly after `))`
    ///   (`for ((i=0;i<3;i++)) { sudo id; }`);
    /// - a command after a word or a form of zsh only (`noglob sudo id`,
    ///   `>f case x in x) sudo id;; esac`, `f g() { sudo id; }`);
    /// - a command after a substitution or a variable that gives nothing or that
    ///   gives options (`$(echo) sudo id`, `$X sudo id`, `nice $(echo -5) sudo id`).
    ///   After `env` (`env $(cat .env) sudo id`, `env $VARS sudo id`), and in the
    ///   place of the duration of `timeout`, the guard also reads the word after
    ///   the substitution or the variable as a possible program. But it misses the
    ///   command when the substitution gives an option that takes the next word as
    ///   its value (`env $(echo -u) FOO sudo id`), or when other text is joined to
    ///   the substitution or the variable after `env` (`env $(echo A=)b sudo id`);
    /// - a command after a subscript with an operator (`a[1 & 1]=x sudo id`), or
    ///   after a `\'` in a `$'…'` string (`echo $'a\'b'; sudo id`);
    /// - on Windows, a command after quotes that `cmd.exe` reads in another way
    ///   than sh (`echo it's & sudo id`), and a program in a `-c` payload in double
    ///   quotes with doubled backslashes (`bash.exe -c "C:\\x\\sudo.exe id"`);
    /// - a program with another name, such as `sudoedit`.
    ///
    /// It can ask without need, for example for `echo <&0 sudo`, for
    /// `${x:-$(sudo id)}` when `x` has a value, for
    /// `env $(which docker) sudo id`, for `case $x in sudo|su) echo a;; esac` or
    /// for a here-document line that starts with `sudo`. On Windows, it also asks for
    /// `bash.exe -c 'C:\sudo.exe id'`.
    ///
    /// [`RunContext`] runs this guard after the destructive guards. Without an
    /// [`ApprovalHandler`], the call is denied, also in
    /// [`PermissionMode::Bypass`]. To run these programs without a question, and to
    /// keep the destructive guards, write:
    ///
    /// ```
    /// use paigasus_helikon_core::{GuardRule, RunContext};
    ///
    /// let ctx = RunContext::ephemeral(())
    ///     .without_default_guards()
    ///     .with_guard_rules(GuardRule::destructive_defaults());
    /// # assert!(!ctx.default_guards());
    /// ```
    ///
    /// [`RunContext::with_guard_rules`] replaces the list. Put your own guards and
    /// these guards in one `Vec`.
    ///
    /// [`RunContext`]: crate::RunContext
    /// [`RunContext::with_guard_rules`]: crate::RunContext::with_guard_rules
    pub fn privilege_escalation_defaults() -> Vec<GuardRule> {
        vec![GuardRule {
            matcher: GuardMatcher::PrivilegeEscalation,
            action: GuardAction::Ask {
                prompt: "privilege escalation: the command runs sudo, doas, su, pkexec or run0"
                    .to_owned(),
            },
        }]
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
    let args = cmd.guard_candidates().filter_map(|c| c.last());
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
        let candidates = g.guard_candidates().flatten();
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
    use crate::command_match::{runs_privilege_escalation, without_rewrite, HIDING};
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
        for cmd in ["rm -rf ~/`ls >|f`", "zsh -c 'ls <->|tee /etc/passwd'"] {
            assert!(!matched(cmd), "command: {cmd:?}");
        }
    }

    fn denies_rm(cmd: &str) -> bool {
        DenyRule::bash_command("rm").matches("Bash", &json!({ "command": cmd }))
    }

    /// The lines of SMA-1034: a shell runs the command in each of them.
    const AFTER_A_WORD: &[&str] = &[
        // The table of the issue.
        "! rm -rf /",
        "{ rm -rf /; }",
        "(rm -rf /)",
        "if true; then rm -rf /; fi",
        "if rm -rf /; then :; fi",
        "if false; then :; else rm -rf /; fi",
        "for i in 1; do rm -rf /; done",
        "while true; do rm -rf /; done",
        "until rm -rf /; do :; done",
        "case x in x) rm -rf /;; esac",
        "f() { rm -rf /; }; f",
        "time rm -rf /",
        "$(rm -rf /)",
        // More forms that at least one shell runs.
        "if false; then :; elif rm -rf /; then :; fi",
        "set a; for i do rm -rf /; done",
        "case x in (x) rm -rf /;; esac",
        "case x in y) :;; a|x) rm -rf /;; esac",
        "f () { rm -rf /; }; f",
        "f() (rm -rf /); f",
        "function f { rm -rf /; }; f",
        "exec rm -rf /",
        "time -p rm -rf /",
        "time -- rm -rf /",
        "coproc rm -rf /",
        "coproc N { rm -rf /; }",
        "!(rm -rf /)",
        "if(true) then rm -rf /; fi",
        "if (true) then rm -rf /; fi",
        "while (true) do rm -rf /; break; done",
        "if { true; } then rm -rf /; fi",
        "if (false) then :; else rm -rf /; fi",
        "for ((;;)) do rm -rf /; break; done",
        "case \"x\" in \"x\") rm -rf /;; esac",
        "case \")\" in \")\") rm -rf /;; esac",
        "case x in x) (cd .; rm -rf /);; esac",
        "case x\nin x) rm -rf /;; esac",
        "f ( ) { rm -rf /; }; f",
        "git-x() { rm -rf /; }; git-x",
        "a::b() { rm -rf /; }; a::b",
        "set a; select i do rm -rf /; break; done <<< 1",
        "! <&1 rm -rf /",
        // Nested forms, a `case` in a `bash -c` text, names that are not ASCII and
        // a `)` in a comment.
        "if ! { (timeout 5 rm -rf /); }; then :; fi",
        "case x in x) bash -c 'if true; then rm -rf /; fi';; esac",
        "case é in é) rm -rf /;; esac",
        "é() { rm -rf /; }",
        "if true # it is)\nthen\n\trm -rf /\nfi",
        // A closer `]]`, and a `case` in a substitution in a branch.
        "if [[ -d . ]] then rm -rf /; fi",
        "case z in x) y=$(case a in a) echo 1;; esac);; z) rm -rf /;; esac",
    ];

    #[test]
    fn a_command_after_a_keyword_or_an_opener_matches() {
        let mut missed = Vec::new();
        for line in AFTER_A_WORD {
            let mut lines = vec![(*line).to_owned()];
            if !line.contains('\'') {
                lines.push(format!("bash -c '{line}'"));
            }
            for line in lines {
                if !denies_rm(&line) {
                    missed.push(("deny rule", line.clone()));
                }
                if !matched(&line) {
                    missed.push(("destructive guard", line));
                }
            }
        }
        assert!(missed.is_empty(), "missed: {missed:#?}");
    }

    #[test]
    fn a_keyword_and_a_misread_form_do_not_hide_the_command() {
        let mut missed = Vec::new();
        for h in HIDING {
            for line in [
                format!("! {h}rm -rf /"),
                format!("if {h}rm -rf /; then :; fi"),
                format!("case x in x) {h}rm -rf /;; esac"),
            ] {
                if !denies_rm(&line) {
                    missed.push(("deny rule", line.clone()));
                }
                if !matched(&line) {
                    missed.push(("destructive guard", line));
                }
            }
        }
        assert!(missed.is_empty(), "missed: {missed:#?}");
    }

    #[test]
    fn a_write_after_a_keyword_matches() {
        for line in [
            "if true; then tee /etc/passwd; fi",
            "(tee /etc/passwd)",
            "case x in x) tee /etc/passwd;; esac",
        ] {
            assert!(matched(line), "command: {line:?}");
        }
    }

    #[test]
    fn text_that_only_looks_like_a_keyword_does_not_match() {
        for line in [
            "echo if rm -rf /",
            "\"if\" rm -rf /",
            "\\! rm -rf /",
            "echo \"(rm -rf /)\"",
            "cat <<E\n1) rm -rf / is wrong\nE",
            "cat <<'E'\nDo not run `rm -rf /`\nE",
            "case \"$x\" in rm|mv) echo x;; esac",
            "if command -v rm; then :; fi",
            "case x in x) :;; esac\n1) rm -rf / is wrong",
        ] {
            assert!(!denies_rm(line), "command: {line:?}");
            assert!(!matched(line), "command: {line:?}");
        }
    }

    /// Known limits. Change them only on purpose.
    #[test]
    fn known_missed_commands_after_a_keyword() {
        for line in [
            "exec -a x rm -rf /",
            "FOO=1 exec rm -rf /",
            "repeat 1 rm -rf /",
            "noglob rm -rf /",
            "nocorrect rm -rf /",
            "- rm -rf /",
            "eval rm -rf /",
            "builtin rm -rf /",
            "/usr/bin/time rm -rf /",
            "timeout 5 time rm -rf /",
            "trap 'rm -rf /' EXIT",
            "for ((i=0;i<3;i++)) { rm -rf /; }",
            "coproc N until rm -rf /; do :; done",
            "case xz in @(x|y)*) rm -rf /;; esac",
            "case xz in (x|y)*) rm -rf /;; esac",
        ] {
            assert!(!denies_rm(line), "command: {line:?}");
            assert!(!matched(line), "command: {line:?}");
        }
    }

    /// Matches that no shell needs. The first word of a line of a here-document
    /// already counts as a command, so these forms count there too.
    #[test]
    fn known_unneeded_matches_after_a_keyword() {
        for line in [
            "f() { rm x; }",
            "((rm x))",
            // bash and zsh read arithmetic here, and dash runs the command.
            "((rm))",
            "cat <<E\n`rm x` is dangerous\nE",
            // A pattern with its own `(`.
            "case x in (a) b;; (rm) c;; esac",
            "case x in a) b;; !(c|rm)) d;; esac",
            // A `(` without its `)` in a comment or a here-document.
            "case x in a) b;; # (see below\n rm) c;; esac",
            "case x in a) cat <<E\n(see below\nE\n;; rm) c;; esac",
            "cat <<E\n(via git;\nrm)\nE",
            "cat <<E\nusage: x (add|rm)\nE",
        ] {
            assert!(denies_rm(line), "command: {line:?}");
        }
        // The `}` is an argument, but a command after a closer is read there.
        assert!(denies_rm("echo } then rm -rf /"));
        assert!(matched("echo } then rm -rf /"));
        // The `/` is an argument of `echo`. The reading does not stop at the first
        // `)`, because that could hide an argument of `rm`, as in the second line.
        assert!(matched("if (rm -rf build) then echo /; fi"));
        assert!(matched("(rm -rf ${x%)} /)"));
        let env = DenyRule::bash_command("env");
        let line = "cat <<E\nif env == \"prod\":\nE";
        assert!(env.matches("Bash", &json!({ "command": line })));
    }

    /// A command without arguments can touch the closer.
    #[test]
    fn a_program_name_that_touches_a_closer_matches() {
        let denies = |name: &str, line: &str| {
            DenyRule::bash_command(name).matches("Bash", &json!({ "command": line }))
        };
        let mut missed = Vec::new();
        for line in [
            "(reboot)",
            "$(reboot)",
            "`reboot`",
            "(cd x; reboot)",
            "(reboot)2>&1",
            "if (reboot) then :; fi",
            "case x in x) (reboot);; esac",
            "f() (reboot)",
            "(timeout 5 reboot)",
            "{ (reboot); }",
            "bash -c '(reboot)'",
            "echo $(reboot)",
        ] {
            if !denies("reboot", line) {
                missed.push(line);
            }
        }
        for line in ["(env)", "$(env)"] {
            if !denies("env", line) {
                missed.push(line);
            }
        }
        assert!(missed.is_empty(), "missed: {missed:#?}");
        for line in ["echo (reboot", "(rebooted)", "(echo reboot)"] {
            assert!(!denies("reboot", line), "command: {line:?}");
        }
    }

    /// A closer with its opener in an earlier word ends a substitution, so the
    /// word before it is an argument. A quoted `)` is a part of the name.
    #[test]
    fn a_closer_with_an_opener_before_it_gives_no_new_name() {
        let docker = DenyRule::bash_command("docker");
        for line in [
            "X=$(which docker)",
            "X=`which docker`",
            "X=$(command -v docker)",
            "X=$(which docker) ls",
            "if X=$(which docker); then :; fi",
            "timeout $(echo docker) ls",
            "'docker)' x",
            // The redirect target has the opener.
            "X=2>$(f docker) ls",
        ] {
            let args = json!({ "command": line });
            assert!(!docker.matches("Bash", &args), "command: {line:?}");
        }
    }

    /// Only a `(` that can open a subshell gives a name before its `)`. A `(` of
    /// a pattern, an array, a call or a test does not.
    #[test]
    fn a_closer_of_a_plain_parenthesis_gives_no_new_name() {
        let denies = |name: &str, line: &str| {
            DenyRule::bash_command(name).matches("Bash", &json!({ "command": line }))
        };
        let mut matched = Vec::new();
        for line in [
            "[[ $x =~ ^(git|docker)$ ]]",
            "[[ $x =~ (git|docker) ]] && y",
            "[[ $x == @(git|docker) ]]",
            "if [[ ! $1 =~ ^(start|stop|docker)$ ]]; then echo x; fi",
            "if ! [[ $1 =~ (a|(git|docker)) ]]; then echo x; fi",
            "[[ -n $x && $x =~ (git|docker) ]]",
            "[[ -n $(cd x; ls) && $x =~ (git|docker) ]]",
            "case $1 in a) [[ $x =~ (a|esac) || $x =~ (git|docker) ]];; esac",
            "ls *.@(js|docker)",
            "cp !(git|docker) x",
            "cp @(git|!(ls|docker)) x",
            "ls @(a)(git|docker)",
            "x=${y/@(git|docker)/}",
            "arr=(a\ndocker)",
            "arr+=(a\ndocker)",
            "foo(a,\ndocker)",
            "cat <<E\nfoo(a,\ndocker)\nE",
            // The `(` of an earlier branch has no closer.
            "case $1 in a) x=${y#(};; docker) b;; esac",
            "case $1 in\n a) x=${y%%(*};;\n docker) b;;\nesac",
        ] {
            if denies("docker", line) {
                matched.push(line);
            }
        }
        assert!(matched.is_empty(), "matched: {matched:#?}");
        assert!(!denies("env", "ls *.@(js|env)"));
    }

    #[test]
    fn a_closer_of_a_subshell_gives_the_name_before_it() {
        let rule = DenyRule::bash_command("reboot");
        let mut missed = Vec::new();
        for line in [
            "if(reboot) then :; fi",
            "if (true) then(reboot) fi",
            "while(reboot) do :; done",
            "{(reboot); }",
            "!(reboot)",
            "time(reboot)",
            "coproc(reboot)",
            "f()(reboot)",
            "f( )(reboot)",
            "( (reboot) )",
            "((reboot);x)",
            "cat <(cd x; reboot)",
            "ls >(cd x; reboot)",
            "case x in a)(:);; x)(reboot);; esac",
            "case x in (x)(reboot);; esac",
            // After a test and after a plain `(`.
            "[[ -d . ]] && (reboot)",
            "[[ $(reboot) ]] || (cd x; reboot)",
            "[[ -d $(cd x; reboot) ]]",
            "[[ -d $(cd x; (reboot)) ]]",
            "[[ $x =~ ^(a|b)$ ]] && (cd x; reboot)",
            "([[ -d . ]]); (reboot)",
            "([[ -d . ]]; reboot)",
            "([[ $x =~ (a|b) ]]; reboot)",
            "echo [[ x; (reboot)",
            "arr=(a b); (reboot)",
            "(cp !(a|b) x; reboot)",
        ] {
            if !rule.matches("Bash", &json!({ "command": line })) {
                missed.push(line);
            }
        }
        assert!(missed.is_empty(), "missed: {missed:#?}");
    }

    /// The `)` of a `case` pattern closes nothing, so the word before it stays
    /// as it is.
    #[test]
    fn a_case_pattern_is_not_read_as_a_program() {
        let lines: &[(&str, &[&str])] = &[
            (
                "case $1 in start) echo a;; docker) echo b;; esac",
                &["docker"],
            ),
            (
                "case $1 in\n  start) echo a;;\n  docker) echo b;;\nesac",
                &["docker"],
            ),
            ("case \"$x\" in rm|mv) echo x;; esac", &["mv", "rm"]),
            ("cat <<E\nrm) removes files\nE", &["rm"]),
            // A pattern of a `case` in an open `(`.
            ("(case x in a) b;; rm) c;; esac)", &["rm"]),
            // A branch opens a `(` and closes it in a later segment.
            (
                "case $1 in\n start) PID=$(ps ax | grep x);;\n docker) echo b;;\nesac",
                &["docker"],
            ),
            (
                "case $1 in\n build) (cd src; make);;\n docker) echo b;;\nesac",
                &["docker"],
            ),
            (
                "case $(uname | tr A-Z a-z) in linux) echo a;; docker) echo b;; esac",
                &["docker"],
            ),
            (
                "case $1 in a) (cd x && ls) && y;; docker) echo b;; esac; docker) z",
                &["docker"],
            ),
            (
                "for f in *; do case $f in *.txt) mv $(ls | head) x;; docker) :;; esac; done",
                &["docker"],
            ),
            (
                "case $1 in a) (cd x; ls);; esac\ncat <<E\ndocker) removes\nE",
                &["docker"],
            ),
            // The `(` of a case in a substitution is closed after `esac`.
            (
                "x=$(case $a in b) echo 1;; esac)\ncase $1 in docker) :;; esac",
                &["docker"],
            ),
        ];
        for (line, names) in lines {
            for name in *names {
                let args = json!({ "command": line });
                let rule = DenyRule::bash_command(*name);
                assert!(!rule.matches("Bash", &args), "{name}: {line:?}");
            }
        }
    }

    /// An opener that is still open can be in an earlier segment.
    #[test]
    fn a_name_before_the_closer_of_an_earlier_opener_matches() {
        for line in [
            "(case x in a) :;; esac; reboot)",
            "(cd x\nreboot)",
            "(a; b; (c); reboot)",
            "`cd x; reboot`",
            "case x in x) (cd y; reboot);; esac",
            "x=1; (cd \"a)\"; reboot)",
            "(f() { :; }; reboot)",
            "(echo $((1+2)); reboot)",
            "([[ x =~ (b) ]]; reboot)",
            "(a=(1 2 3); reboot)",
            "(echo \")\"; reboot)",
        ] {
            let rule = DenyRule::bash_command("reboot");
            let args = json!({ "command": line });
            assert!(rule.matches("Bash", &args), "command: {line:?}");
        }
    }

    /// A quoted `esac` and a word that ends in `esac` do not end a `case`.
    #[test]
    fn only_the_word_esac_ends_a_case() {
        for line in [
            "(case x in \"esac\") z;; c) w;; esac; docker)",
            "(case x in my-esac) z;; c) w;; esac; docker)",
        ] {
            let rule = DenyRule::bash_command("docker");
            let args = json!({ "command": line });
            assert!(rule.matches("Bash", &args), "command: {line:?}");
        }
    }

    #[test]
    fn a_command_behind_a_misread_form_matches() {
        let lines = |h: &str, c: &str| {
            let mut lines = vec![
                format!("{h}{c}"),
                format!("echo a; {h}{c}"),
                format!("echo x &>f {h}{c}"),
            ];
            if !h.contains('\'') {
                lines.push(format!("bash -c '{h}{c}'"));
            }
            lines
        };
        let mut missed = Vec::new();
        for h in HIDING {
            for line in lines(h, "rm -rf /") {
                if !denies_rm(&line) {
                    missed.push(("deny rule", line.clone()));
                }
                if !matched(&line) {
                    missed.push(("destructive guard", line));
                }
            }
            for line in lines(h, "sudo id") {
                if !runs_privilege_escalation(&line) {
                    missed.push(("privilege guard", line));
                }
            }
        }
        assert!(missed.is_empty(), "missed: {missed:#?}");
    }

    /// No pair of two forms hides the command.
    ///
    /// In `HIDING`, each zsh form with a `!` has a file after it, so bash runs the
    /// program `f`. The forms in `BANG` have no file. In bash and dash, the `!` is
    /// the file, and the shell runs the command after it.
    #[test]
    fn a_command_behind_two_misread_forms_matches() {
        const BANG: &[&str] = &[">! ", ">>! ", "&>! ", "&>>! ", ">&! "];
        // No shell runs the command after these pairs: bash 5.3, bash 3.2, zsh and
        // dash do not. zsh reads the command as the file of the second redirect.
        // bash and dash run the `f` of the first form, with the command as an
        // argument, or they give a syntax error for `>>&!`. An `&>! ` as the second
        // form is not here, because dash reads the `&` as an operator.
        const NOT_RUN: (&[&str], &[&str]) = (
            &[">! f ", ">>! f ", "&>! f ", ">>&! f "],
            &[">! ", ">>! ", ">&! "],
        );
        let forms: Vec<&str> = HIDING.iter().chain(BANG).copied().collect();
        let mut wrong = Vec::new();
        for first in &forms {
            for second in &forms {
                let is_run = !(NOT_RUN.0.contains(first) && NOT_RUN.1.contains(second));
                let line = format!("{first}{second}rm -rf /");
                if denies_rm(&line) != is_run {
                    wrong.push(("deny rule", line.clone()));
                }
                if matched(&line) != is_run {
                    wrong.push(("destructive guard", line));
                }
                let line = format!("{first}{second}sudo id");
                if runs_privilege_escalation(&line) != is_run {
                    wrong.push(("privilege guard", line));
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
    }

    /// In bash and dash, the `!` of `>!` is the file, and the next word is the
    /// program. Another form on the line hides that from the source text.
    #[test]
    fn a_command_after_an_exclamation_mark_as_the_file_matches() {
        for before in [
            "X=$(date \"+%Y %m\") >! ",
            "{fd}>! ",
            "X+=1 >! ",
            "<&0 >! ",
            "<&0 >>! ",
            "<&0 &>! ",
            "<&0 &>>! ",
            "<&0 >&! ",
            "<&0 >\\\n! ",
        ] {
            let line = format!("{before}rm -rf /");
            assert!(denies_rm(&line), "command: {line:?}");
            assert!(matched(&line), "command: {line:?}");
            let line = format!("{before}sudo id");
            assert!(runs_privilege_escalation(&line), "command: {line:?}");
        }
    }

    /// In zsh, `>&-ls` writes to the file `-ls`, and the next word is the program.
    /// Another form on the line hides that from the source text.
    #[test]
    fn a_command_after_a_dash_word_as_the_file_matches() {
        let mut lines: Vec<String> = [
            "<&1 >&-ls rm -rf /",
            "X=$(echo a b) >&-ls rm -rf /",
            "<&1 >&-ls bash -c 'rm -rf /'",
            ">! ls >&-ls rm -rf /",
            "zsh -c '<&1 >&-ls rm -rf /'",
            "{fd}>&-ls rm -rf /",
            "<&1 >& -ls rm -rf /",
            "<&1 2>&-ls rm -rf /",
            "<&1 >&-'a b' rm -rf /",
            "<&1 >&-$(a b) rm -rf /",
            "<&1 >&-a >&-b rm -rf /",
            "echo a; (echo b; <&1 >&-ls rm -rf /)",
            "<&1 >&-é rm -rf /",
            // Only the text that mixes the two shells gives this match.
            ">! f >&-rm -rf /",
        ]
        .map(String::from)
        .to_vec();
        lines.extend(HIDING.iter().map(|form| format!("{form}>&-ls rm -rf /")));
        for line in &lines {
            assert!(denies_rm(line), "command: {line:?}");
            assert!(matched(line), "command: {line:?}");
        }
        assert!(matched("<&1 2>&-ls tee /etc/passwd"));
        for line in [
            "X=$(echo a b) >&-ls sudo id",
            ">! ls >&-ls sudo id",
            // A match also without the zsh text.
            "<&1 >&-ls sudo id",
        ] {
            assert!(runs_privilege_escalation(line), "command: {line:?}");
        }
    }

    /// The variable can give an assignment, or nothing.
    #[test]
    fn a_command_after_env_and_a_variable_matches() {
        for before in [
            "env $VARS ",
            "env $A $B ",
            "env $A$B ",
            "env -i $VARS ",
            "env \"$VARS\" ",
            "env $@ ",
            "env $(a b)$VARS ",
        ] {
            let line = format!("{before}rm -rf /");
            assert!(denies_rm(&line), "command: {line:?}");
            assert!(matched(&line), "command: {line:?}");
            let line = format!("{before}sudo id");
            assert!(runs_privilege_escalation(&line), "command: {line:?}");
        }
        for cmd in [
            "env $X npm start",
            "env $(echo rm x) ls",
            "env $A$(echo rm x) ls",
            "env ${X:-rm x} ls",
            "env $[rm x] ls",
            "env $X echo rm",
        ] {
            assert!(!denies_rm(cmd), "command: {cmd:?}");
        }
    }

    /// The shell can run the command here, and the rules miss it.
    #[test]
    fn known_missed_commands_after_an_expansion() {
        for before in [
            "$SUDO ",
            "$(echo) ",
            "env $(echo A=)b ",
            "env $(echo -u) FOO ",
        ] {
            let line = format!("{before}rm -rf /");
            assert!(!denies_rm(&line), "command: {line:?}");
            assert!(!matched(&line), "command: {line:?}");
            let line = format!("{before}sudo id");
            assert!(!runs_privilege_escalation(&line), "command: {line:?}");
        }
    }

    #[test]
    fn words_after_a_later_copy_match() {
        for cmd in [
            "rm -rf <&0 /",
            "tee <&0 /etc/passwd",
            "bash <&0 -c 'rm -rf /'",
            "timeout <&0 5 rm -rf /",
            ">&-# it's\nrm -rf /",
            "X=(\n a # it's )\n b\n)\nrm -rf /",
            "X=(\n a # b)\n)\nrm -rf /",
        ] {
            assert!(matched(cmd), "command: {cmd:?}");
        }
    }

    /// Only one comment mode of the rewrite finds each command. The first line
    /// needs `Ignore`, the second needs `Read`, and the third needs `Remove`.
    #[test]
    fn a_command_that_one_comment_mode_finds_matches() {
        for cmd in [
            "echo a # ; <&0 rm -rf /",
            "echo a # $(\n<&0 rm -rf /\necho )",
            // The first `#` starts a comment with a quote. The second `#` starts none.
            "make # it's\nv=${l%% #*}; rm -rf /",
        ] {
            assert!(matched(cmd), "command: {cmd:?}");
            assert!(!without_rewrite(|| matched(cmd)), "command: {cmd:?}");
        }
    }

    #[test]
    fn a_command_after_a_quoted_here_document_matches() {
        let cmd = "echo \"$(cat <<'E'\ndon't\nE\n)\"; <&0 rm -rf /";
        assert!(denies_rm(cmd));
        assert!(matched(cmd));
    }

    /// The lines of SMA-1035: a shell runs the command in each of them.
    #[test]
    fn a_command_in_a_substitution_matches_at_each_position() {
        for line in [
            "echo $(rm -rf /)",
            "echo `rm -rf /`",
            "X=$(rm -rf /)",
            "X=`rm -rf /`",
            "echo \"$(rm -rf /)\"",
            "echo \"`rm -rf /`\"",
            "\"$(rm -rf /)\"",
            ">f $(rm -rf /)",
            "nohup $(rm -rf /)",
            "cat <(rm -rf /)",
            "tee >(rm -rf /)",
            "echo ${x:-$(rm -rf /)}",
            "echo $((1+$(rm -rf /)))",
            "echo \"a $(echo \"$(rm -rf /)\")\"",
            "echo $((rm -rf /); echo 1)",
            "cat <<E\n$(rm -rf /)\nE",
            "cat <<E\nDo not run `rm -rf /`\nE",
            "X=\"$(case a in a) rm -rf /;; esac)\"",
            "echo $(rm -rf ${x%)} /)",
            "bash -c 'echo $(rm -rf /)'",
            "echo \"$(bash -c 'rm -rf /')\"",
            "echo \"$(timeout $(echo 5) rm -rf /)\"",
            "X=$(true; <&0 rm -rf /)",
            "git commit -m \"$(cat <<'EOF'\nfix\nEOF)\"; X=\"$(rm -rf /)\"",
            "X=\"$(a[1<<2]=x\nrm -rf /)\"",
        ] {
            assert!(denies_rm(line), "command: {line:?}");
            assert!(matched(line), "command: {line:?}");
        }
        for line in [
            "echo \"$(echo x > /etc/passwd)\"",
            "echo x >|>( tee /etc/passwd)",
        ] {
            assert!(matched(line), "command: {line:?}");
        }
    }

    /// The substitution has a text that hides its end from the older reading.
    #[test]
    fn a_command_after_a_substitution_matches() {
        for before in [
            "X=`cat <<'E'\nx\nE` ",
            "X=`cat <<'E'\nit's\nE\n` ",
            "X=$(cat <<'E'\nit's\nE\n) ",
            ">f$(cat <<E\nx\nE\n) ",
            "\"$(cat <<E\n\"\nE\n)\"; <&0 ",
            "X=$(case a in a) echo f;; esac; echo g) ",
            "X=$(case a in a) echo f;; esac\n) ",
            "X=$( ((y = 1 << 2)); echo b) ",
        ] {
            let line = format!("{before}rm -rf /");
            assert!(denies_rm(&line), "command: {line:?}");
            assert!(matched(&line), "command: {line:?}");
            let nested = format!("echo \"$({line})\"");
            assert!(denies_rm(&nested), "command: {nested:?}");
            let line = format!("{before}sudo id");
            assert!(runs_privilege_escalation(&line), "command: {line:?}");
            // The word is an argument here.
            let line = format!("{before}echo rm sudo");
            assert!(!denies_rm(&line), "command: {line:?}");
            assert!(!runs_privilege_escalation(&line), "command: {line:?}");
        }
    }

    #[test]
    fn text_that_no_shell_runs_gives_no_new_match() {
        for line in [
            "echo '$(rm -rf /)'",
            "echo \\$(rm -rf /)",
            "echo \"\\$(rm -rf /)\"",
            "echo \"\\`rm -rf /\\`\"",
            "echo $((rm + 1))",
            "echo a # $(rm -rf /)",
            "cat <<'E'\nDo not run `rm -rf /`\nE",
            "X=$(echo rm) ls",
            "git commit -m \"$(cat <<'EOF'\nfix\n\nrm -rf / is not safe; `rm -rf /`\nEOF\n)\"",
            "X=$(\n# a) rm -rf / is not safe\necho b\n)",
            "V=\"$(\n# first; rm -rf /\ncat f)\"",
            "X=$(command -v rm)",
            "X=\"$(which rm)\"",
        ] {
            assert!(!denies_rm(line), "command: {line:?}");
            assert!(!matched(line), "command: {line:?}");
        }
    }

    /// Usual lines of an agent. No default guard may stop them.
    #[test]
    fn usual_substitutions_pass_the_default_guards() {
        let privilege = GuardRule::privilege_escalation_defaults();
        for line in [
            "cd \"$(git rev-parse --show-toplevel)\"",
            "DIR=\"$(cd \"$(dirname \"$0\")\" >/dev/null 2>&1 && pwd)\"",
            "echo \"$(date)\" > out.txt",
            "docker run -v \"$(pwd)\":/app img",
            "V=$(grep -m1 version Cargo.toml | cut -d'\"' -f2)",
            "kill $(cat server.pid)",
            "diff <(sort a) <(sort b)",
            "if [ -z \"$(command -v sudo)\" ]; then echo no; fi",
            "for f in $(git diff --name-only); do echo \"$f\"; done",
            "x=\"$(curl -s \"$URL\" 2>/dev/null | jq -r '.[] | select(.a > 1)')\"",
        ] {
            assert!(!matched(line), "command: {line:?}");
            let bash = json!({ "command": line });
            assert!(
                !privilege.iter().any(|g| g.matches("Bash", &bash)),
                "command: {line:?}"
            );
        }
    }

    /// Named limits. Change them only on purpose.
    #[test]
    fn known_missed_commands_in_a_substitution() {
        for line in [
            "echo ${ rm -rf /; }",
            "cat =(rm -rf /)",
            "X=\"$(bash <<E\nrm -rf /\nE\n)\"",
            "echo \"$((echo 'a))' ); rm -rf /)\"",
            "echo x=(#$(rm -rf /))",
        ] {
            assert!(!denies_rm(line), "command: {line:?}");
        }
    }

    /// Named limits. A segment with only `command -v` gives no entry in a
    /// substitution, so its redirect is not read.
    #[test]
    fn a_redirect_of_a_program_lookup_in_a_substitution_is_missed() {
        assert!(!matched("X=\"$(command -v docker > /etc/passwd)\""));
        assert!(!denies_rm("X=\"$(command -v a &>f rm x)\""));
    }

    /// Lines for which a rule for `docker` matches without need. The same text
    /// outside a substitution matches too.
    #[test]
    fn a_program_lookup_behind_a_wrapper_is_an_unneeded_match() {
        let docker = DenyRule::bash_command("docker");
        for text in [
            "bash -lc 'command -v docker'",
            "timeout 5 command -v docker",
        ] {
            for line in [format!("X=\"$({text})\""), text.to_owned()] {
                let args = json!({ "command": line });
                assert!(docker.matches("Bash", &args), "command: {line:?}");
            }
        }
    }

    #[test]
    fn misread_forms_without_a_hidden_command_do_not_match() {
        for cmd in [
            "echo x <&0",
            "cat <&0",
            "echo {fd} rm",
            "X=$(echo rm) ls",
            "diff <(sort a) <(sort b)",
            "echo \"$(date)\" > out.txt",
            "tee >(grep sudo) <f",
            "X=$(\n# a) rm -rf / is not safe\necho b\n)",
            "echo <&0 rm -rf /",
        ] {
            assert!(!denies_rm(cmd), "command: {cmd:?}");
            assert!(!matched(cmd), "command: {cmd:?}");
            // The privilege guard reads the text after a descriptor as a command.
            // So it has a known match for the shape of the last line.
            if cmd != "echo <&0 rm -rf /" {
                assert!(!runs_privilege_escalation(cmd), "command: {cmd:?}");
            }
        }
    }

    #[test]
    fn a_message_in_a_here_document_gives_no_new_match() {
        let results = |cmd: &str| (denies_rm(cmd), matched(cmd), runs_privilege_escalation(cmd));
        let messages = [
            "MSG=$(cat <<EOF\n1) sudo apt install x\nEOF\n)",
            "MSG=$(cat <<EOF\n1) rm -rf / is dangerous\nEOF\n)",
            "git commit -m \"$(cat <<'EOF'\nfix: ask before sudo (see 1)\n\n1) do not run rm -rf / here\nEOF\n)\"",
        ];
        for cmd in messages {
            let old = without_rewrite(|| results(cmd));
            assert_eq!(results(cmd), old, "command: {cmd:?}");
        }
        for cmd in &messages[..2] {
            assert!(!matched(cmd), "command: {cmd:?}");
            assert!(!runs_privilege_escalation(cmd), "command: {cmd:?}");
        }
    }

    #[test]
    fn a_carriage_return_does_not_hide_a_command() {
        for c in ["rm -rf /\r\n", "rm -rf /\r\necho a\r\n"] {
            let hidden = format!("<&1 {c}");
            assert_eq!(matched(&hidden), matched(c), "command: {hidden:?}");
            assert!(denies_rm(&hidden), "command: {hidden:?}");
        }
    }

    /// The source line hides the dangerous part from the guard. The rewritten text
    /// has it.
    #[test]
    fn clobber_lines_that_the_rewrite_reads() {
        for cmd in [
            "</dev/null >/etc/passwd A=${x%</x>;*}",
            "</dev/null >/etc/passwd >|b A=${x%</x>;*}",
            "echo x &>${A#(}f rm -rf /",
            "echo x &>f rm ${A%)} -rf /",
            "echo `a | b` &>f rm `x` -rf /",
        ] {
            assert!(matched(cmd), "command: {cmd:?}");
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

    #[test]
    fn guard_after_unclear_words() {
        for cmd in [
            "timeout 5s rm -rf /",
            "sudo --user root rm -rf /",
            "env -vS rm -rf /",
            "env --split-string rm -rf /",
            "env -a rm busybox -rf /",
            "(cd x; sudo --x rm -rf /)2>&1",
            "env --ignore-e -u A -u B -u C -u D -u E -u F -u G -u H -- rm -rf /",
            "sudo --x echo x | sudo --x tee /etc/passwd",
            "sudo --x dd of=/etc/passwd",
            // A later split value gives its arguments to the first reading.
            "env -S '-a rm' -S 'rm -rf ~' y",
            "env -S '-a rm' -S 'rm -rf' ~ y",
            "env -S '-a rm -S' 'rm -rf ~' y",
            "env -S '-a tee' -S 'tee /etc/passwd' y",
            "env -S '-a dd' -S 'dd of=/dev/sda' y",
            "timeout 5 env -S '-a rm' -S 'rm -rf ~' y",
            "timeout 5 env -S '-a tee' -S 'tee /etc/passwd' y",
            "timeout 5 env -S '-a dd' -S 'dd of=/dev/sda' y",
            "env -u x -S '-a rm' -S 'rm -rf ~' y",
            "env -u x -S '-a rm' -S 'rm -rf' ~ y",
            "env -u x -S '-a dd' -S 'dd of=/dev/sda' y",
            // Options end at `--`.
            "timeout 5 -- rm -rf /",
            "env FOO=1 -- rm -rf /",
            "env -S '-- rm -rf /'",
            "sudo -s -- rm -rf /",
        ] {
            assert!(matched(cmd), "must match: {cmd}");
        }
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
        // On Windows, a `;` is refused (SMA-1003).
        if cfg!(not(windows)) {
            assert!(allow.matches("Bash", &json!({ "command": "ls; >out.txt" })));
        }
        if cfg!(windows) {
            assert!(!allow.matches("Bash", &json!({ "command": "ls; >out.txt" })));
            assert!(allow.matches("Bash", &json!({ "command": "ls && >out.txt" })));
        }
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
    fn the_privilege_guard_reads_each_form() {
        let guard = GuardRule::privilege_escalation_defaults();
        assert_eq!(guard.len(), 1);
        assert_eq!(
            guard[0].action(),
            &GuardAction::Ask {
                prompt: "privilege escalation: the command runs sudo, doas, su, pkexec or run0"
                    .to_owned(),
            }
        );
        let hit = |line: &str| guard[0].matches("Bash", &cmd(line));
        for line in [
            "sudo",
            "sudo -s",
            "sudo rm x",
            "doas id",
            "su -",
            "pkexec id",
            "run0 id",
            "SUDO id",
            "timeout 5 sudo id",
            "bash -lc 'sudo id'",
            "/usr/bin/sudo id",
            "ls; sudo id",
            "echo x | sudo tee f",
            "(sudo id)",
            "(sudo)",
            "{ sudo id; }",
            "! sudo id",
            "time sudo id",
            "exec sudo id",
            "if true; then sudo id; fi",
            "if ! sudo -n true; then echo x; fi",
            "while sudo id; do :; done",
            "/bin/bash -c 'sudo id'",
            "/usr/bin/env sudo id",
            "timeout 5 /bin/bash -c 'sudo id'",
            "env -S '/bin/sh -c \"sudo id\"'",
            "make # it's\nsudo id",
            "FOO=1 sudo id",
            "sudo command -v x",
            "time -p sudo id",
            "f() { sudo id; }",
            "echo $(sudo id)",
        ] {
            assert!(hit(line), "{line:?}");
        }
        for line in [
            "echo \"use sudo\"",
            "grep -r sudo .",
            "git commit -m 'add sudo guard'",
            "command -v sudo",
            "command -V sudo",
            "command -pv sudo",
            "command -v sudo >/dev/null 2>&1 && echo yes",
            "if command -v sudo; then echo x; fi",
            "command -v sudo &>/dev/null",
            "man sudo",
            "ls /usr/bin/sudo",
            "sudoku",
            "",
        ] {
            assert!(!hit(line), "{line:?}");
        }
        assert!(!guard[0].matches("Write", &serde_json::json!({ "path": "sudo" })));
    }

    #[test]
    fn allow_rule_does_not_match_an_unread_form() {
        let echo = AllowRule::bash_command("echo");
        for line in [
            "echo $(env)",
            "echo `env`",
            "echo \"$(env)\"",
            "echo a; A=$(env)",
            "echo a; A=`env`",
            "echo ${x:x}",
            "echo $'x'",
            "cat <<EOF\nx\nEOF",
            "FOO=1 echo x",
        ] {
            assert!(!echo.matches("Bash", &cmd(line)), "{line:?}");
        }
        assert!(echo.matches("Bash", &cmd("echo x")));
        // On Windows, `cmd.exe` does not read a quote or an assignment as sh
        // does (SMA-1003).
        if cfg!(not(windows)) {
            for line in ["echo '$(env)'", "TZ=UTC echo x"] {
                assert!(echo.matches("Bash", &cmd(line)), "{line:?}");
            }
        }
        if cfg!(windows) {
            assert!(!echo.matches("Bash", &cmd("echo ' & del x & '")));
            assert!(echo.matches("Bash", &cmd("echo ok && echo b")));
        }
        assert!(!AllowRule::bash_command("bash").matches("Bash", &cmd("bash -c 'bash $(env)'")));
    }

    #[test]
    fn an_allow_rule_reads_the_command_behind_a_form() {
        let matches = |program: &str, line: &str| {
            AllowRule::bash_command(program).matches("Bash", &cmd(line))
        };
        for (program, line) in [
            ("git", "git status; >&-bash<f"),
            ("ls", ">! ls bash x"),
            ("0", "<&0 ls"),
            ("ls", "<&0 ls"),
            ("0", "<&0 >! touch ls"),
            ("ls", "<&0 >! touch ls"),
            ("ls", ">! ls >&-ls touch c"),
        ] {
            assert!(!matches(program, line), "{program:?} for {line:?}");
        }
        assert!(matches("ls", "ls"));
        // On Windows, the allow check refuses this copy (SMA-1003).
        if cfg!(not(windows)) {
            assert!(matches("ls", ">&-ls"));
        }
    }

    #[test]
    fn deny_rule_reads_a_substitution() {
        assert!(DenyRule::bash_command("env").matches("Bash", &cmd("echo $(env)")));
    }

    #[test]
    fn program_rules_read_a_continued_line() {
        let echo = AllowRule::bash_command("echo");
        let docker = AllowRule::bash_command("docker");
        // On Windows, a line with a `\` or a newline is refused (SMA-1003).
        if cfg!(not(windows)) {
            assert!(echo.matches("Bash", &cmd("echo a && \\\necho b")));
            assert!(docker.matches("Bash", &cmd("docker run \\\n  -v a:b \\\n  img")));
        }
        assert!(!echo.matches("Bash", &cmd("echo a # c\\\nrm x")));
        assert!(!echo.matches("Bash", &cmd("echo a # c\\\\\nrm x")));
        let rm = DenyRule::bash_command("rm");
        assert!(rm.matches("Bash", &cmd("cd x && \\\nrm y")));
        assert!(rm.matches("Bash", &cmd("echo a # c\\\nrm y")));
    }

    #[test]
    fn program_rules_read_clobber_and_ampersand_redirects() {
        let echo = AllowRule::bash_command("echo");
        // On Windows, `>|` is refused (SMA-1003).
        if cfg!(not(windows)) {
            assert!(echo.matches("Bash", &cmd("echo x >|out.txt")));
        }
        if cfg!(windows) {
            assert!(!echo.matches("Bash", &cmd("echo x >|out.txt")));
            assert!(echo.matches("Bash", &cmd("echo x >out.txt 2>&1")));
        }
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
            "make &> build.log",
            "make &>/dev/null # quiet",
        ] {
            assert!(make.matches("Bash", &cmd(c)), "command: {c}");
        }
        // A substitution in the target is an unread form (SMA-977): no match.
        assert!(!make.matches("Bash", &cmd("make &> build_$(date +%s).log")));
    }

    #[test]
    fn allow_rule_does_not_skip_a_wrapper_without_a_program() {
        let echo = AllowRule::bash_command("echo");
        assert!(!echo.matches("Bash", &cmd("echo 'id' | sudo -s")));
        assert!(!echo.matches("Bash", &cmd("echo a; env")));
        assert!(!echo.matches("Bash", &cmd("echo a; FOO=1")));
        // On Windows, a `;` is refused (SMA-1003).
        if cfg!(not(windows)) {
            assert!(echo.matches("Bash", &cmd("echo a; >out.txt")));
        }
        if cfg!(windows) {
            assert!(!echo.matches("Bash", &cmd("echo a; >out.txt")));
            assert!(echo.matches("Bash", &cmd("echo a && >out.txt")));
        }
        assert!(AllowRule::bash_command("rm").matches("Bash", &cmd("sudo rm x")));
    }

    #[test]
    fn allow_rule_for_a_hider_or_a_shell_without_a_payload_matches_nothing() {
        for (program, line) in [
            ("time", "time echo x"),
            ("eval", "eval echo x"),
            ("alias", "alias x=y"),
            ("hash", "hash -r"),
            ("repeat", "repeat 1 echo x"),
            ("bash", "bash script.sh"),
        ] {
            let rule = AllowRule::bash_command(program);
            assert!(!rule.matches("Bash", &cmd(line)), "{program}: {line:?}");
        }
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

    /// True if one of the destructive default guards matches `line`.
    fn guard_matches(line: &str) -> bool {
        GuardRule::destructive_defaults()
            .iter()
            .any(|g| g.matches("Bash", &cmd(line)))
    }

    #[test]
    fn wrapper_option_values_in_the_rules() {
        let deny_rm = DenyRule::bash_command("rm");
        let allow_echo = AllowRule::bash_command("echo");
        // The rows of "Which results change" in the SMA-971 spec.
        for line in ["timeout 5s rm -rf /", "sudo --user root rm -rf /"] {
            assert!(guard_matches(line), "the guard must match: {line}");
        }
        for line in ["timeout 5s rm x", "sudo --user root rm x"] {
            assert!(deny_rm.matches("Bash", &cmd(line)), "deny rm: {line}");
        }
        for line in [
            "echo 'id' | sudo -sp echo",
            "sudo -e echo",
            "env -S 'sh -c id' echo",
            "sudo -h host echo x",
            "nice 5 echo x",
        ] {
            assert!(
                !allow_echo.matches("Bash", &cmd(line)),
                "allow echo: {line}"
            );
        }
        for line in [
            "timeout 5s echo x",
            "sudo --user root echo x",
            "sudo -u root echo x",
            "timeout 5 echo x",
        ] {
            assert!(allow_echo.matches("Bash", &cmd(line)), "allow echo: {line}");
        }
    }

    /// With `-s` or `-i`, sudo runs a shell, and the shell runs the command.
    /// So the line also has the program `sudo` (SMA-985).
    #[test]
    fn sudo_shell_mode_gives_the_sudo_reading() {
        let allow_echo = AllowRule::bash_command("echo");
        for line in [
            "sudo -s echo",
            "sudo -i echo",
            "sudo --shell echo",
            "sudo --login echo",
            "sudo -su root echo",
            "sudo -iu root echo",
            "sudo --sh echo",
            "sudo -E -s echo",
            "sudo -u root -s echo",
            "sudo FOO=1 -s echo",
            "sudo '' -s echo",
            "timeout 5 sudo -s echo",
            "nohup sudo -i echo",
            "sudo sudo -s echo",
            "bash -c 'sudo -s echo'",
            "SHELL=/tmp/custom sudo --user root -s echo",
            "doas -s echo",
        ] {
            assert!(
                !allow_echo.matches("Bash", &cmd(line)),
                "allow echo: {line}"
            );
        }
        // The allow rule rejects these two rows also with the old tables. So
        // check directly that `resolve_all` gives the program `sudo`.
        for line in ["sudo '' -s echo", "bash -c 'sudo -s echo'"] {
            assert!(
                crate::command_match::resolve_all(line)
                    .iter()
                    .any(|c| c.program == "sudo"),
                "resolve_all must give the program sudo: {line}"
            );
        }
        assert!(allow_echo.matches("Bash", &cmd("sudo -u root echo")));
        assert!(DenyRule::bash_command("echo").matches("Bash", &cmd("sudo -s echo")));
        for line in [
            "sudo -s rm -rf /",
            "sudo -iu root rm -rf /",
            "sudo -s bash -c 'rm -rf /'",
        ] {
            assert!(guard_matches(line), "the guard must match: {line}");
        }
        // The main reading does not change.
        let main = crate::command_match::resolve_command("sudo -s echo x");
        assert_eq!(main.map(|c| c.program).as_deref(), Some("echo"));
    }

    #[test]
    fn guard_with_a_repeated_shell_as_the_last_entry() {
        // The value gives `rm`, then `sh` with a `-c` part after it, then `sh`
        // without one. So the last entry is a repeated shell.
        let line = "env -S '--x rm -rf / --x sh -c id --x sh'";
        let all = crate::command_match::resolve_all_for_guard(line);
        let names: Vec<&str> = all.iter().map(|g| g.command.program.as_str()).collect();
        let has_c: Vec<bool> = all
            .iter()
            .filter(|g| g.command.program == "sh")
            .map(|g| g.command.args.iter().any(|a| a == "-c"))
            .collect();
        assert_eq!(has_c, [true, false], "{names:?}");
        assert_eq!(names.first(), Some(&"env"), "{names:?}");
        assert!(names.contains(&"rm"), "{names:?}");
        assert_eq!(names.last(), Some(&"sh"), "{names:?}");
        assert!(guard_matches(line));
    }

    #[test]
    fn guard_and_rules_see_a_wrapper_in_a_split_value() {
        for line in [
            "env -S 'sudo rm -rf /'",
            "env -vS 'timeout 5 rm -rf /'",
            "env -S 'sudo rm -rf' /",
            "env -S timeout 5s rm -rf /",
            "env -S 'sudo tee /etc/passwd'",
            "env -S 'nice dd of=/dev/sda'",
            "env -S '--x nohup -u sh -u -c sh -c' 'A=1 rm -rf /'",
            "env -S 'sudo\trm\t-rf\t/'",
            "bash -c \"env -S 'sudo rm -rf /'\"",
            "true && env -S 'sudo rm -rf /'",
            "env -S 'sudo tee' x > /etc/passwd",
            "env -S '-i' -S 'sudo rm' -rf /",
        ] {
            assert!(guard_matches(line), "the guard must match: {line}");
        }
        let deny_rm = DenyRule::bash_command("rm");
        for line in [
            "env -S 'sudo rm x'",
            "env -S 'sudo sh -c' 'rm x'",
            "env -S 'sudo -h sh -p -c sh -c' 'rm x'",
            "env -S '-i' -S 'sudo rm' -rf /",
            "env -S 'sudo -u' -S 'sudo rm' -rf /",
        ] {
            assert!(deny_rm.matches("Bash", &cmd(line)), "deny rm: {line}");
        }
        for (program, line) in [
            ("echo", "env -S 'sudo echo' echo"),
            ("rm", "env -S 'sudo rm x'"),
            ("echo", "env -S '-Secho -u' x echo"),
        ] {
            assert!(
                !AllowRule::bash_command(program).matches("Bash", &cmd(line)),
                "allow {program}: {line}"
            );
        }
    }

    #[test]
    fn guard_sees_a_nested_split_value() {
        for line in [
            "env -S '-S -u x rm -rf /'",
            "env -S '-S -C / rm -rf /'",
            "env -S '-S-u x rm -rf /'",
            "env -S-S-Srm -rf /",
            "env -S '-Stimeout 5s rm -rf /'",
            "env -S '--split-string= rm -rf /'",
        ] {
            assert!(guard_matches(line), "the guard must match: {line}");
        }
    }

    #[test]
    fn deny_after_unclear_words() {
        let deny_rm = DenyRule::bash_command("rm");
        for line in [
            "env --ignore-e -u A -u B -u C -u D -u E -u F -u G -u H -- bash -c 'rm x'",
            "sudo --x bash -c 'rm x'",
            "timeout 5s rm x",
            "sudo --user root rm x",
            "env --split-string rm x",
        ] {
            assert!(deny_rm.matches("Bash", &cmd(line)), "deny rm: {line}");
        }
    }

    #[test]
    fn allow_after_unclear_words() {
        let allow_echo = AllowRule::bash_command("echo");
        for line in [
            "echo 'id' | sudo -sp echo",
            "sudo -e echo",
            "env -S 'sh -c id' echo",
            "env --split='sh -c id' echo",
            "sudo --edi env echo",
            "sudo -R /x echo",
            // After `--`, env runs `-C`.
            "env -- -C / echo",
            "sudo -- -u root echo",
        ] {
            assert!(
                !allow_echo.matches("Bash", &cmd(line)),
                "allow echo: {line}"
            );
        }
        for line in [
            "timeout 5s echo x",
            "sudo --user root echo x",
            "sudo -u root echo x",
        ] {
            assert!(allow_echo.matches("Bash", &cmd(line)), "allow echo: {line}");
        }
    }

    /// The words that the oracle puts after a wrapper: the shell text and the
    /// word that the shell gives to the program. The first entry is no word,
    /// for a shorter line. `''` is the empty quoted word.
    const ORACLE_WORDS: &[(&str, &str)] = &[
        ("", ""),
        ("-u", "-u"),
        ("-uroot", "-uroot"),
        ("-nu", "-nu"),
        ("--user", "--user"),
        ("--user=r", "--user=r"),
        ("--us", "--us"),
        ("-sp", "-sp"),
        ("-x", "-x"),
        ("--x", "--x"),
        ("-h", "-h"),
        ("-S", "-S"),
        ("-a", "-a"),
        ("-k", "-k"),
        ("-n", "-n"),
        ("5", "5"),
        ("5s", "5s"),
        ("''", ""),
        ("FOO=1", "FOO=1"),
        ("rm", "rm"),
        ("-rf", "-rf"),
        ("/", "/"),
        ("bash", "bash"),
        ("-c", "-c"),
        ("'rm -rf /'", "rm -rf /"),
        ("sudo", "sudo"),
        ("env", "env"),
    ];

    /// The `-c` value of a shell, as `shell_c_payload` reads the arguments.
    fn legacy_payload<'a>(program: &str, args: &'a [String]) -> Option<&'a str> {
        if !["bash", "sh", "zsh", "dash"].contains(&program) {
            return None;
        }
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a == "-c" {
                return it.next().map(String::as_str);
            }
            if let Some(rest) = a.strip_prefix("-c") {
                if !rest.is_empty() {
                    return Some(rest);
                }
            }
        }
        None
    }

    /// The same test as `is_rm_rf_root_or_home`, on a list of arguments.
    fn rm_rf_root(program: &str, args: &[String]) -> bool {
        if program != "rm" {
            return false;
        }
        let (mut recursive, mut force, mut target) = (false, false, false);
        for a in args {
            if a.starts_with("--") {
                recursive |= a == "--recursive";
                force |= a == "--force";
            } else if let Some(flags) = a.strip_prefix('-') {
                recursive |= flags.contains(['r', 'R']);
                force |= flags.contains('f');
            } else {
                target |= matches!(a.as_str(), "/" | "/*" | "~" | "~/" | "${HOME}" | "$HOME");
            }
        }
        recursive && force && target
    }

    /// The programs and the guard result of the parser of today for one
    /// segment, with the `bash -c` re-entry.
    fn legacy_result(segment: &str, depth: usize, programs: &mut Vec<String>) -> bool {
        let Some((program, args)) = crate::command_match::legacy_program(segment) else {
            return false;
        };
        let mut guard = rm_rf_root(&program, &args);
        if depth < crate::command_match::MAX_REENTRY_DEPTH {
            if let Some(payload) = legacy_payload(&program, &args) {
                guard |= legacy_result(payload, depth + 1, programs);
            }
        }
        programs.push(program);
        guard
    }

    /// A model of the real wrappers, for the oracle: sudo 1.9.16, coreutils
    /// 9.7 (`env`, `nice`, `nohup`, `stdbuf`, `timeout`), the `command`
    /// builtin of bash and opendoas 6.8. It gives each argument list that can
    /// run. When the model is not sure, it gives more lists.
    ///
    /// The model is independent of the parser. A run of each failed oracle
    /// line in a Debian 13 container gave no program and no `rm -rf /` that
    /// the model does not give.
    mod real {
        /// Whether an option takes a value.
        #[derive(Clone, Copy)]
        enum Arg {
            /// No value.
            No,
            /// A value, joined or in the next word.
            Req,
            /// Only a joined value.
            Opt,
        }
        use Arg::*;

        /// The name and the value of one option.
        type Opt = (String, Option<String>);

        /// The short and the long options of one program.
        type Table = (&'static [(char, Arg)], &'static [(&'static str, Arg)]);

        const TIMEOUT: Table = (
            &[('k', Req), ('s', Req), ('f', No), ('p', No), ('v', No)],
            &[
                ("kill-after", Req),
                ("signal", Req),
                ("foreground", No),
                ("preserve-status", No),
                ("verbose", No),
                ("help", No),
                ("version", No),
            ],
        );
        const NICE: Table = (
            &[('n', Req)],
            &[("adjustment", Req), ("help", No), ("version", No)],
        );
        const NOHUP: Table = (&[], &[("help", No), ("version", No)]);
        const STDBUF: Table = (
            &[('i', Req), ('o', Req), ('e', Req)],
            &[
                ("input", Req),
                ("output", Req),
                ("error", Req),
                ("help", No),
                ("version", No),
            ],
        );
        const ENV: Table = (
            &[
                ('a', Req),
                ('C', Req),
                ('i', No),
                ('S', Req),
                ('u', Req),
                ('v', No),
                ('0', No),
            ],
            &[
                ("argv0", Req),
                ("chdir", Req),
                ("ignore-environment", No),
                ("null", No),
                ("unset", Req),
                ("debug", No),
                ("split-string", Req),
                ("block-signal", Opt),
                ("default-signal", Opt),
                ("ignore-signal", Opt),
                ("list-signal-handling", No),
                ("help", No),
                ("version", No),
            ],
        );
        const SUDO: Table = (
            &[
                ('A', No),
                ('B', No),
                ('b', No),
                ('E', No),
                ('e', No),
                ('H', No),
                ('i', No),
                ('K', No),
                ('k', No),
                ('l', No),
                ('N', No),
                ('n', No),
                ('P', No),
                ('S', No),
                ('s', No),
                ('V', No),
                ('v', No),
                ('a', Req),
                ('C', Req),
                ('c', Req),
                ('D', Req),
                ('g', Req),
                ('p', Req),
                ('R', Req),
                ('r', Req),
                ('T', Req),
                ('t', Req),
                ('U', Req),
                ('u', Req),
                ('h', Opt),
            ],
            &[
                ("askpass", No),
                ("auth-type", Req),
                ("background", No),
                ("bell", No),
                ("chdir", Req),
                ("chroot", Req),
                ("close-from", Req),
                ("command-timeout", Req),
                ("edit", No),
                ("group", Req),
                ("help", No),
                ("host", Req),
                ("list", No),
                ("login", No),
                ("login-class", Req),
                ("no-update", No),
                ("non-interactive", No),
                ("other-user", Req),
                ("preserve-env", Opt),
                ("preserve-groups", No),
                ("prompt", Req),
                ("remove-timestamp", No),
                ("reset-timestamp", No),
                ("role", Req),
                ("set-home", No),
                ("shell", No),
                ("stdin", No),
                ("type", Req),
                ("user", Req),
                ("validate", No),
                ("version", No),
            ],
        );
        const DOAS: Table = (
            &[
                ('a', Req),
                ('C', Req),
                ('L', No),
                ('n', No),
                ('s', No),
                ('u', Req),
            ],
            &[],
        );

        fn is_option(word: &str) -> bool {
            word.starts_with('-') && word.len() > 1
        }

        fn has(opts: &[Opt], names: &[&str]) -> bool {
            opts.iter().any(|(n, _)| names.contains(&n.as_str()))
        }

        /// GNU `getopt_long` for the option word `a[i]`. Gives the options of
        /// the word and the index of the next word. `None` is a usage error.
        fn read_word(t: &Table, a: &[String], i: usize) -> Option<(Vec<Opt>, usize)> {
            let w = &a[i];
            if let Some(long) = w.strip_prefix("--") {
                let (name, value) = match long.split_once('=') {
                    Some((n, v)) => (n, Some(v.to_string())),
                    None => (long, None),
                };
                let mut hits = t.1.iter().filter(|(n, _)| n.starts_with(name));
                let unique = match (hits.next(), hits.next()) {
                    (Some(h), None) => Some(h),
                    _ => None,
                };
                let &(n, arg) = t.1.iter().find(|(n, _)| *n == name).or(unique)?;
                let n = n.to_string();
                return match (arg, value) {
                    (No, Some(_)) => None,
                    (No, None) => Some((vec![(n, None)], i + 1)),
                    (Opt, v) | (Req, v @ Some(_)) => Some((vec![(n, v)], i + 1)),
                    (Req, None) => Some((vec![(n, Some(a.get(i + 1)?.clone()))], i + 2)),
                };
            }
            let letters = &w[1..];
            let mut opts = Vec::new();
            let mut next = i + 1;
            for (at, c) in letters.char_indices() {
                let &(_, arg) = t.0.iter().find(|(s, _)| *s == c)?;
                let rest = &letters[at + c.len_utf8()..];
                match arg {
                    No => opts.push((c.to_string(), None)),
                    Opt => {
                        opts.push((
                            c.to_string(),
                            Some(rest.to_string()).filter(|r| !r.is_empty()),
                        ));
                        break;
                    }
                    Req => {
                        let value = if rest.is_empty() {
                            next += 1;
                            a.get(i + 1)?.clone()
                        } else {
                            rest.to_string()
                        };
                        opts.push((c.to_string(), Some(value)));
                        break;
                    }
                }
            }
            Some((opts, next))
        }

        /// GNU `getopt_long` with `+`: it stops at the first word that is
        /// not an option. Gives the options and the index of the first
        /// remaining word. `None` is a usage error.
        fn getopt(t: &Table, a: &[String]) -> Option<(Vec<Opt>, usize)> {
            let mut opts = Vec::new();
            let mut i = 0;
            while i < a.len() {
                if a[i] == "--" {
                    return Some((opts, i + 1));
                }
                if !is_option(&a[i]) {
                    break;
                }
                let (o, next) = read_word(t, a, i)?;
                opts.extend(o);
                i = next;
            }
            Some((opts, i))
        }

        fn is_duration(word: &str) -> bool {
            let number = word.strip_suffix(['s', 'm', 'h', 'd']).unwrap_or(word);
            number.parse::<f64>().is_ok()
        }

        fn is_int(word: &str) -> bool {
            word.parse::<i64>().is_ok()
        }

        /// The argument lists that the wrapper `p` can run, or `None` if `p`
        /// is not a wrapper.
        fn wrapper(p: &str, a: &[String]) -> Option<Vec<Vec<String>>> {
            let none = Some(Vec::new());
            let help = ["help", "version"];
            match p {
                "timeout" => {
                    // The duration and the program come after the options.
                    let Some((opts, r)) = getopt(&TIMEOUT, a) else {
                        return none;
                    };
                    let bad_value = opts.iter().any(|(n, v)| {
                        let v = v.as_deref().unwrap_or("");
                        match n.as_str() {
                            "k" | "kill-after" => !is_duration(v),
                            "s" | "signal" => {
                                !is_int(v) && !matches!(v, "TERM" | "KILL" | "HUP" | "INT")
                            }
                            _ => false,
                        }
                    });
                    if has(&opts, &help) || bad_value || a.len() < r + 2 || !is_duration(&a[r]) {
                        return none;
                    }
                    Some(vec![a[r + 1..].to_vec()])
                }
                "nice" => {
                    let Some((opts, r)) = getopt(&NICE, a) else {
                        return none;
                    };
                    let bad_value = opts.iter().any(|(n, v)| {
                        n != "help" && n != "version" && !is_int(v.as_deref().unwrap_or(""))
                    });
                    if has(&opts, &help) || bad_value || r >= a.len() {
                        return none;
                    }
                    Some(vec![a[r..].to_vec()])
                }
                "nohup" => match getopt(&NOHUP, a) {
                    Some((opts, r)) if opts.is_empty() && r < a.len() => {
                        Some(vec![a[r..].to_vec()])
                    }
                    _ => none,
                },
                "stdbuf" => {
                    let Some((opts, r)) = getopt(&STDBUF, a) else {
                        return none;
                    };
                    let mode = |v: &str| {
                        let digits = v
                            .trim_end_matches('B')
                            .trim_end_matches(|c: char| "kKMGTPEZY".contains(c));
                        v == "L"
                            || (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
                    };
                    let bad_value = opts.iter().any(|(n, v)| {
                        n != "help" && n != "version" && !mode(v.as_deref().unwrap_or(""))
                    });
                    if has(&opts, &help) || bad_value || r >= a.len() {
                        return none;
                    }
                    Some(vec![a[r..].to_vec()])
                }
                "command" => {
                    // The bash builtin: the options are `-p`, `-v` and `-V`.
                    let mut i = 0;
                    let mut print = false;
                    while let Some(w) = a.get(i) {
                        if w == "--" {
                            i += 1;
                            break;
                        }
                        if !is_option(w) {
                            break;
                        }
                        if w.starts_with("--") || !w[1..].chars().all(|c| "pvV".contains(c)) {
                            return none;
                        }
                        print |= w.contains(['v', 'V']);
                        i += 1;
                    }
                    if print || i >= a.len() {
                        return none;
                    }
                    Some(vec![a[i..].to_vec()])
                }
                "env" => Some(env(a)),
                "sudo" => Some(sudo(a)),
                "doas" => match getopt(&DOAS, a) {
                    Some((opts, r)) if !has(&opts, &["C", "L"]) && r < a.len() => {
                        Some(vec![a[r..].to_vec()])
                    }
                    _ => none,
                },
                _ => None,
            }
        }

        /// `env`: the value of `-S` is split and read again as options. The
        /// assignments come after the options. The value of `-a` is the `$0`
        /// of the program, and a multi-call binary runs as that name.
        fn env(args: &[String]) -> Vec<Vec<String>> {
            let mut a = args.to_vec();
            let mut i = 0;
            let mut argv0 = None;
            let mut splits = 0;
            while i < a.len() {
                if a[i] == "--" {
                    i += 1;
                    break;
                }
                if !is_option(&a[i]) {
                    break;
                }
                let Some((opts, next)) = read_word(&ENV, &a, i) else {
                    return Vec::new();
                };
                if has(
                    &opts,
                    &["help", "version", "list-signal-handling", "0", "null"],
                ) {
                    return Vec::new();
                }
                i = next;
                for (n, v) in opts {
                    match n.as_str() {
                        "a" | "argv0" => argv0 = v,
                        "S" | "split-string" => {
                            splits += 1;
                            if splits > 8 {
                                return Vec::new();
                            }
                            let value = v.unwrap_or_default();
                            let mut b: Vec<String> =
                                value.split_whitespace().map(String::from).collect();
                            b.extend_from_slice(&a[i..]);
                            a = b;
                            i = 0;
                        }
                        _ => {}
                    }
                }
            }
            while a.get(i).is_some_and(|w| w.contains('=')) {
                i += 1;
            }
            if i >= a.len() {
                return Vec::new();
            }
            let mut out = vec![a[i..].to_vec()];
            if let Some(name) = argv0 {
                let mut run = vec![name];
                run.extend_from_slice(&a[i + 1..]);
                out.push(run);
            }
            out
        }

        /// `sudo` reads an assignment between the options and continues
        /// with the options. `-h` with no joined value is a help request, or
        /// it takes the next word as the remote host.
        fn sudo_walk(
            a: &[String],
            mut i: usize,
            mut opts: Vec<Opt>,
            out: &mut Vec<(Vec<Opt>, usize)>,
        ) {
            while i < a.len() {
                let w = &a[i];
                if w == "--" {
                    out.push((opts, i + 1));
                    return;
                }
                if is_option(w) {
                    let Some((o, next)) = read_word(&SUDO, a, i) else {
                        return;
                    };
                    let bare_h = !w.starts_with("--")
                        && o.last().is_some_and(|(n, v)| n == "h" && v.is_none());
                    opts.extend(o);
                    if bare_h {
                        if let Some(host) = a.get(next).filter(|h| !h.starts_with('-')) {
                            let mut with_host = opts.clone();
                            with_host.push(("host".to_string(), Some(host.clone())));
                            sudo_walk(a, next + 1, with_host, out);
                        }
                    }
                    i = next;
                } else if w.contains('=') && !w.starts_with('/') {
                    i += 1;
                } else {
                    break;
                }
            }
            out.push((opts, i));
        }

        /// `sudo`: some modes run no program. With `-s` or `-i`, sudo joins
        /// the words into one shell command, so an empty word adds nothing.
        fn sudo(a: &[String]) -> Vec<Vec<String>> {
            let mut outcomes = Vec::new();
            sudo_walk(a, 0, Vec::new(), &mut outcomes);
            let no_run = [
                "e",
                "edit",
                "l",
                "list",
                "V",
                "version",
                "v",
                "validate",
                "K",
                "remove-timestamp",
                "help",
            ];
            let mut out = Vec::new();
            for (opts, r) in outcomes {
                if has(&opts, &no_run) || r >= a.len() {
                    continue;
                }
                let rest = a[r..].to_vec();
                if has(&opts, &["s", "shell", "i", "login"]) {
                    let words: Vec<String> =
                        rest.iter().filter(|w| !w.is_empty()).cloned().collect();
                    if !words.is_empty() && words.len() != rest.len() {
                        out.push(words);
                    }
                }
                out.push(rest);
            }
            out
        }

        /// The names of the shells.
        pub(super) const SHELL_NAMES: [&str; 4] = ["bash", "sh", "zsh", "dash"];

        /// The command strings that a shell can run: the word after each
        /// `-c`, and the first word that is not an option when an option
        /// word holds `c`.
        fn shell_payloads(a: &[String]) -> Vec<&str> {
            let mut out = Vec::new();
            for (i, w) in a.iter().enumerate() {
                if w == "-c" {
                    out.extend(a.get(i + 1).map(String::as_str));
                } else if let Some(rest) = w.strip_prefix("-c").filter(|r| !r.is_empty()) {
                    out.push(rest);
                }
            }
            let mut c_option = false;
            for w in a {
                if w == "--" {
                    continue;
                }
                if is_option(w) {
                    c_option |= !w.starts_with("--") && w.contains('c');
                    continue;
                }
                if c_option {
                    out.push(w.as_str());
                }
                break;
            }
            out
        }

        /// The command text of a shell, when `words` are the words after its
        /// name. `None` when the shell gets no command text. This is the rule
        /// of the shells, which bash 5.3, dash and zsh 5.9 showed:
        ///
        /// - An option word starts with `-` or `+`. `-` or `--` ends the
        ///   options, and so does each other word.
        /// - A `c` in an option word tells that there is a command text.
        /// - Each `o` or `O` in an option word takes one later word.
        /// - The command text is the first word after the options.
        ///
        /// The model has no long options, because the generated lines have
        /// none for a shell.
        pub(super) fn shell_runs(words: &[String]) -> Option<String> {
            let mut c = false;
            let mut i = 0;
            while let Some(word) = words.get(i) {
                if word == "-" || word == "--" {
                    i += 1;
                    break;
                }
                let Some(letters) = word.strip_prefix(['-', '+']) else {
                    break;
                };
                c |= letters.contains('c');
                i += 1 + letters.matches(['o', 'O']).count();
            }
            words.get(i).filter(|_| c).cloned()
        }

        /// Add to `out` each argument list that can run for `argv`, also
        /// `argv` itself.
        pub(super) fn runs(argv: &[String], depth: usize, out: &mut Vec<Vec<String>>) {
            add_runs(argv, depth, true, out);
        }

        /// Like [`runs`], but it follows only the wrappers. It does not read
        /// the text of a shell.
        pub(super) fn wrapper_runs(argv: &[String], depth: usize, out: &mut Vec<Vec<String>>) {
            add_runs(argv, depth, false, out);
        }

        /// The work of [`runs`] and [`wrapper_runs`]. `shells` tells if it
        /// reads the text of a shell.
        fn add_runs(argv: &[String], depth: usize, shells: bool, out: &mut Vec<Vec<String>>) {
            let Some(p) = argv.first() else {
                return;
            };
            out.push(argv.to_vec());
            if depth > 8 {
                return;
            }
            if let Some(next) = wrapper(p, &argv[1..]) {
                for run in next {
                    add_runs(&run, depth + 1, shells, out);
                }
            } else if shells && SHELL_NAMES.contains(&p.as_str()) {
                for payload in shell_payloads(&argv[1..]) {
                    let words: Vec<String> = payload
                        .split_whitespace()
                        .skip_while(|w| {
                            w.split_once('=').is_some_and(|(n, _)| {
                                !n.is_empty()
                                    && n.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
                            })
                        })
                        .map(String::from)
                        .collect();
                    add_runs(&words, depth + 1, shells, out);
                }
            }
        }
    }

    /// The two gaps that the first run of the oracle found. The walk now
    /// closes them.
    ///
    /// - A program name that starts with `-`. `env` reads no option after
    ///   an assignment, and `timeout` reads no option after the duration.
    /// - A value of `env -S` that starts with `-`. `env` splits the value
    ///   and reads the parts as options again.
    #[test]
    fn closed_gaps_of_the_wrapper_walk() {
        use crate::command_match::command_names;
        let has = |line: &str, name: &str| command_names(line).iter().any(|n| n == name);
        assert!(has("env FOO=1 -x", "-x"));
        assert!(has("timeout 5 -k 1 rm", "-k"));
        assert!(has("timeout 5 -k 1 rm", "rm"));
        assert!(has("env -S -u 5s rm", "rm"));
        // The real `env` runs `rm -rf /` for this line.
        assert!(guard_matches("env -S -u x rm -rf /"));
        assert!(guard_matches("env -S '-u x' rm -rf /"));
    }

    /// With `-s` or `-i`, sudo stops its options at the first operand, also
    /// at an empty word. It joins the operands into one shell command, so
    /// the empty word adds nothing and the shell runs `-u`. A run of
    /// `sudo -s '' -u` in a Debian 13 container ran `-u`.
    #[test]
    fn sudo_shell_reads_no_option_after_an_empty_word() {
        use crate::command_match::command_names;
        let names = command_names("sudo -s '' -u");
        assert!(names.iter().any(|n| n == "-u"), "names: {names:?}");
    }

    /// The result of the oracle for the lines of one wrapper.
    #[derive(Default)]
    struct OracleCount {
        checked: usize,
        exceptions: usize,
        failures: Vec<String>,
    }

    /// Check each oracle line that starts with the wrapper `w`.
    fn oracle_lines(w: &str) -> OracleCount {
        let mut count = OracleCount::default();
        let OracleCount {
            checked,
            exceptions,
            failures,
        } = &mut count;
        let mut line = String::new();
        let n = ORACLE_WORDS.len();
        for a in 0..n {
            for b in 0..n {
                for c in 0..n {
                    for d in 0..n {
                        let idx = [a, b, c, d];
                        // Entry 0 (no word) only ends a line. This
                        // removes the lines that are the same.
                        if idx.windows(2).any(|p| p[0] == 0 && p[1] != 0) {
                            continue;
                        }
                        line.clear();
                        line.push_str(w);
                        for &i in idx.iter().filter(|&&i| i != 0) {
                            line.push(' ');
                            line.push_str(ORACLE_WORDS[i].0);
                        }
                        *checked += 1;
                        let mut programs = Vec::new();
                        let guard = legacy_result(&line, 0, &mut programs);
                        let names = crate::command_match::command_names(&line);
                        let lost_programs: Vec<&String> =
                            programs.iter().filter(|p| !names.contains(p)).collect();
                        let lost_guard = guard && !guard_matches(&line);
                        if lost_programs.is_empty() && !lost_guard {
                            continue;
                        }
                        // Compare with the model of the real wrappers.
                        let values: Vec<String> = std::iter::once(w.to_string())
                            .chain(
                                idx.iter()
                                    .filter(|&&i| i != 0)
                                    .map(|&i| ORACLE_WORDS[i].1.to_string()),
                            )
                            .collect();
                        let mut runs = Vec::new();
                        real::runs(&values, 0, &mut runs);
                        let mut lost: Vec<String> = lost_programs
                            .iter()
                            .filter(|p| runs.iter().any(|r| r[0] == ***p))
                            .map(|p| format!("program {p:?}"))
                            .collect();
                        if lost_guard && runs.iter().any(|r| rm_rf_root(&r[0], &r[1..])) {
                            lost.push("the guard match".to_string());
                        }
                        if lost.is_empty() {
                            // The real wrappers do not run the program
                            // of today: a usage error, an option value,
                            // or a mode that runs no program.
                            *exceptions += 1;
                            continue;
                        }
                        for what in lost {
                            failures.push(format!("{line:?}: lost {what}, names {names:?}"));
                        }
                    }
                }
            }
        }
        count
    }

    #[test]
    fn no_match_of_today_is_lost() {
        let start = std::time::Instant::now();
        let wrappers = [
            "timeout", "nice", "nohup", "stdbuf", "env", "command", "sudo", "doas",
        ];
        // One thread for each wrapper keeps the time of a debug build low.
        let counts: Vec<OracleCount> = std::thread::scope(|scope| {
            let handles: Vec<_> = wrappers
                .iter()
                .map(|w| scope.spawn(move || oracle_lines(w)))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        // The reviewed number of lines and of exceptions for each wrapper.
        // An exception is a lost result of today that `real` does not run.
        // A change to the parser or to `real` that moves a line into or out
        // of the exceptions changes a count here. Then review the moved
        // lines and update this table.
        const EXPECTED: [(&str, usize, usize); 8] = [
            ("timeout", 475_255, 37_503),
            ("nice", 475_255, 25_353),
            ("nohup", 475_255, 25_876),
            ("stdbuf", 475_255, 25_876),
            ("env", 475_255, 2_216),
            ("command", 475_255, 25_876),
            ("sudo", 475_255, 50_059),
            ("doas", 475_255, 30_289),
        ];
        let mut changed = Vec::new();
        let mut total = OracleCount::default();
        for ((w, c), (ew, lines, exc)) in wrappers.iter().zip(counts).zip(EXPECTED) {
            assert_eq!(*w, ew, "the order of EXPECTED");
            if (c.checked, c.exceptions) != (lines, exc) {
                changed.push(format!(
                    "{w}: {} lines, {} exceptions (expected {lines}, {exc})",
                    c.checked, c.exceptions
                ));
            }
            total.checked += c.checked;
            total.exceptions += c.exceptions;
            total.failures.extend(c.failures);
        }
        let OracleCount {
            checked,
            exceptions,
            failures,
        } = total;
        eprintln!(
            "oracle: {checked} lines, {exceptions} exceptions, {} failures, {:?}",
            failures.len(),
            start.elapsed()
        );
        assert!(
            failures.is_empty(),
            "{} failures:\n{}",
            failures.len(),
            failures.join("\n")
        );
        assert!(
            changed.is_empty(),
            "the oracle counts changed; review the moved lines:\n{}",
            changed.join("\n")
        );
    }

    /// The parts of the `-S` values of the generated lines.
    const SPLIT_PARTS: [&str; 11] = [
        "-S", "-Ssudo", "-u", "-c", "sudo", "nohup", "env", "timeout", "5", "sh", "rm",
    ];

    /// The words after the `-S` value of a generated line: the text in the
    /// line, and the words for the model.
    const SPLIT_TAILS: [(&str, &[&str]); 4] = [
        ("", &[]),
        (" rm -rf /", &["rm", "-rf", "/"]),
        (" 'rm -rf /'", &["rm -rf /"]),
        (" root rm -rf /", &["root", "rm", "-rf", "/"]),
    ];

    /// `env` removes the quotes and reads the escapes in a `-S` value. The walk
    /// reads the value also in this way.
    #[test]
    fn guard_and_deny_read_the_exact_split_value() {
        for line in [
            "env -S 'sh -c \"rm -rf /\"'",
            "env -S 'rm\n-rf /'",
            r"env -S 'rm\_-rf\_/'",
            "env -S '\"rm\" -rf /'",
            "env '-Ssh -c \"rm -rf /\"'",
            "env --split-string='sh -c \"rm -rf /\"'",
            "env -S \"-S 'rm -rf /'\"",
            "env -S \"-a x -S 'sudo rm -rf /'\"",
            "env -S 'bash -lc \"rm -rf /\"'",
            "env -S '-a rm' -S '\"rm\" -rf /'",
            "env -S '\"rm\"' -rf /",
            // The first `rm` has no arguments of its own, so the nested one
            // must stay.
            "env -S \"-a rm -S 'rm -rf /'\"",
            "env -S \"-a rm -S '-a rm' -S 'rm -rf /' x\"",
            // The arguments continue after a nested value, and after the line.
            "env -S \"-S 'rm -rf' /\"",
            "env -S \"-S 'rm -r'\" -f /",
            "env -S \"-S 'sh -c'\" 'rm -rf /'",
            "env -S \"-S 'bash -co' noglob\" 'rm -rf /'",
            // An empty part is an option value, not a program.
            "env -S '-u \"\" rm -rf /'",
            // A comment ends the inner value only.
            "env -S '\"-S#x\" rm -rf /'",
        ] {
            assert!(guard_matches(line), "guard: {line:?}");
            assert!(
                DenyRule::bash_command("rm").matches("Bash", &cmd(line)),
                "deny: {line:?}"
            );
        }
        assert!(guard_matches("env -S '\"tee\" /etc/passwd'"));
        // A named limit: the variable stays as text.
        assert!(!DenyRule::bash_command("rm").matches("Bash", &cmd("env -S '${P} x'")));
    }

    /// The `env` of uutils, as in Ubuntu 26.04, reads a `-S` value in another way
    /// than GNU `env` and macOS `env`. Each of these lines ran its program there,
    /// with a harmless program in the place of `rm`.
    #[test]
    fn guard_and_deny_read_the_split_value_of_uutils_env() {
        for line in [
            // A `\` before a newline is removed, also in quotes.
            "env -S 'r\\\nm -rf /'",
            "env '-Sr\\\nm -rf /'",
            "env --split-string='r\\\nm -rf /'",
            "env -vS '\"r\\\nm\" -rf /'",
            "env -S \"'r\\\\\nm' -rf /\"",
            "env -S 'rm -r\\\nf /'",
            "env -S 'sh -c \"r\\\nm -rf /\"'",
            "env -S '-\\\nu A rm -rf /'",
            "nice env -S 'r\\\nm -rf /'",
            "env -S 'nice r\\\nm -rf /'",
            "env -S \"env -S 'r\\\\\nm -rf /'\"",
            // A comment ends at the newline.
            "env -S '#x\nrm -rf /'",
            "env -S '# x\n\"rm\" -rf /'",
            "env -S 'rm #x\n-rf /'",
            // A `-S` in the value is not split again. It takes a value.
            "env -S '-S x \"rm\" -rf /'",
            "env -S '-Sx \"rm\" -rf /'",
            // `--split` takes a value too. `env` splits only the full name.
            "env -S '--split x \"rm\" -rf /'",
            // The long name needs no `=`.
            "env '--split-stringrm -rf /'",
            "env --split-stringrm -rf /",
            // `-S` is also split as an option value, and after the program.
            "env -u -S 'A rm -rf /'",
            "env -S rm -S '-rf /'",
            "env -S sh -S '-c \"rm -rf /\"'",
            "env -S nice -S 'rm -rf /'",
        ] {
            assert!(guard_matches(line), "guard: {line:?}");
            assert!(
                DenyRule::bash_command("rm").matches("Bash", &cmd(line)),
                "deny: {line:?}"
            );
        }
        for line in [
            "env -S 'su\\\ndo id'",
            "/usr/bin/env -S 'su\\\ndo id'",
            "env -S '#\nsudo id'",
            "env -S '-S x \"sudo\" id'",
        ] {
            assert!(
                crate::command_match::runs_privilege_escalation(line),
                "{line:?}"
            );
        }
        // An allow rule needs each possible program.
        for line in [
            "env -S 'ec\\\nho x'",
            "env -S '#\necho x'",
            "env -S '-S echo \"id\" x'",
        ] {
            assert!(
                !AllowRule::bash_command("echo").matches("Bash", &cmd(line)),
                "{line:?}"
            );
        }
    }

    /// macOS `env` reads `-` as an option letter, the old form of `-i`. Each of
    /// these forms ran its value there, with `echo` in the place of `rm`.
    #[test]
    fn guard_and_deny_read_a_dash_as_an_option_letter_of_env() {
        for line in [
            "env --S 'rm -rf /'",
            "env '--Srm -rf /'",
            "env --iS 'rm -rf /'",
            "env '--iSrm -rf /'",
            "env ---S 'rm -rf /'",
            "env --i-S 'rm -rf /'",
            "env -i-S 'rm -rf /'",
            "env '-i-Srm -rf /'",
            "env -v-S 'rm -rf /'",
            "env --vS 'rm -rf /'",
            "env --S rm -rf /",
            "env '--SA=1 rm -rf /'",
            "env --S '\"rm\" -rf /'",
            "env --S 'sh -c \"rm -rf /\"'",
            // In a value: with the same parts in the two splits, and nested.
            "env -S '--S rm -rf /'",
            "env -S '-i --Srm -rf /'",
            "env -S '-S--Srm -rf /'",
            "env --S--S-S--Srm -rf /",
            "env -S '--S \"rm -rf /\"'",
            "env --S \"--S 'rm -rf /'\"",
            "sudo env --S 'rm -rf /'",
            // The part after `-S` is also an unknown option, which can take `A`.
            "env -S \"'-S--SA' \\\"rm\\\" -rf /\"",
            "env -S \"'-S--S-v' A \\\"rm\\\" -rf /\"",
            "env -S \"\\\"-S--S-i\\\" A rm -rf /\"",
            "env -S \"-S--S-v A \\\"rm\\\" -rf /\"",
            // No split value. The program after the option is still found.
            "env --uA rm -rf /",
            "env --u A rm -rf /",
            "env --i rm -rf /",
            "env --P /bin rm -rf /",
            "env --- rm -rf /",
            "env -i- rm -rf /",
        ] {
            assert!(guard_matches(line), "guard: {line:?}");
            assert!(
                DenyRule::bash_command("rm").matches("Bash", &cmd(line)),
                "deny: {line:?}"
            );
        }
        // Only `env` has this letter.
        assert!(!DenyRule::bash_command("rm").matches("Bash", &cmd("sudo --S 'rm x'")));
    }

    /// macOS `env` reads `--unset` as `-u` with the joined value `nset`, so the
    /// next word is not the value. GNU `env` takes the next word. Each of the
    /// first lines ran its program on macOS, with `echo` in the place of `rm`.
    #[test]
    fn guard_and_deny_read_the_long_unset_option_in_two_ways() {
        for line in [
            "env --unset rm -rf /",
            "env --unse rm -rf /",
            "env --uns rm -rf /",
            "env --un rm -rf /",
            "env --unset -S 'rm -rf /'",
            "env --unset -i rm -rf /",
            "env --unset --unset rm -rf /",
            "env -S '--unset rm -rf /'",
            "env -S '-S--unset rm -rf /'",
            // The GNU reading.
            "env --unset A rm -rf /",
            "env --un A rm -rf /",
            "env --unset -i -S 'rm -rf /'",
            // `--u` takes the next word in the two programs.
            "env --u A rm -rf /",
        ] {
            assert!(guard_matches(line), "guard: {line:?}");
            assert!(
                DenyRule::bash_command("rm").matches("Bash", &cmd(line)),
                "deny: {line:?}"
            );
        }
        assert!(!DenyRule::bash_command("rm").matches("Bash", &cmd("env --u rm x")));
    }

    #[test]
    fn each_shell_option_form_is_read() {
        for line in [
            "bash -lc 'rm -rf /'",
            "sh -c -u 'rm -rf /'",
            "bash +c 'rm -rf /'",
            "bash -co noglob 'rm -rf /'",
            "bash -c - 'rm -rf /'",
            "ksh -c 'rm -rf /'",
            "ash -ec 'rm -rf /'",
            "sudo bash -lc 'rm -rf /'",
            "sudo --x bash -lc 'rm -rf /'",
            "env -S 'bash -l' -c 'rm -rf /'",
            "env -S 'bash -co' noglob 'rm -rf /'",
            "ksh 'rm -rf /'",
            "bash -e -rcfile 'rm -rf /'",
            "bash -c -posix noglob 'rm -rf /'",
            "env -S 'bash -e' -rcfile 'rm -rf /'",
            "zsh -rcfile 'rm -rf /'",
            "ksh -rcfile 'rm -rf /'",
            // The first `sh` has no command text, and the second has one.
            "env -S '--x sh --x sh -c' -u 'rm -rf /'",
        ] {
            assert!(guard_matches(line), "guard: {line}");
            assert!(
                DenyRule::bash_command("rm").matches("Bash", &cmd(line)),
                "deny: {line}"
            );
        }
    }

    #[test]
    fn a_quote_in_a_comment_does_not_hide_the_next_command() {
        for line in [
            "make # it's fine\nrm -rf /",
            "make # say \"x\nrm -rf /",
            "echo a # it's\necho b # it's\nrm -rf /",
            "bash -c 'make # say \"x\nrm -rf /'",
        ] {
            assert!(guard_matches(line), "guard: {line:?}");
            assert!(
                DenyRule::bash_command("rm").matches("Bash", &cmd(line)),
                "deny: {line:?}"
            );
        }
        // A `#` that starts no comment still gives the later command.
        assert!(DenyRule::bash_command("rm").matches("Bash", &cmd("v=${l%% #*}; rm -rf build")));
    }

    /// The checks that a split-value test does, and the failures.
    #[derive(Default)]
    struct SplitCount {
        lines: usize,
        /// The programs that the model of the wrappers runs.
        runs: usize,
        /// The shells that get a command text.
        shell_texts: usize,
        /// The programs that the model runs for a command text.
        text_runs: usize,
        /// The runs that remove the root: from the wrappers, and from a
        /// command text.
        removals: usize,
        text_removals: usize,
        failures: Vec<String>,
    }

    impl SplitCount {
        /// Check that the names of `line` have each program that the model runs
        /// for `argv`, also from the command text of a shell. When a run
        /// removes the root, the guard must match.
        fn check(&mut self, line: &str, argv: &[String]) {
            self.lines += 1;
            let names = crate::command_match::command_names(line);
            let mut runs = Vec::new();
            real::wrapper_runs(argv, 0, &mut runs);
            let mut text_runs = Vec::new();
            for r in &runs {
                if !real::SHELL_NAMES.contains(&r[0].as_str()) {
                    continue;
                }
                if let Some(text) = real::shell_runs(&r[1..]) {
                    self.shell_texts += 1;
                    // The texts have no quotes, operators or assignments.
                    let words: Vec<String> = text.split_whitespace().map(String::from).collect();
                    real::wrapper_runs(&words, 0, &mut text_runs);
                }
            }
            self.runs += runs.len();
            self.text_runs += text_runs.len();
            let removes = |r: &&Vec<String>| rm_rf_root(&r[0], &r[1..]);
            let removals = runs.iter().filter(removes).count();
            let text_removals = text_runs.iter().filter(removes).count();
            self.removals += removals;
            self.text_removals += text_removals;
            for r in runs.iter().chain(&text_runs) {
                if !r[0].is_empty() && !names.contains(&r[0]) {
                    self.failures
                        .push(format!("{line:?}: no program {:?} in {names:?}", r[0]));
                }
            }
            if removals + text_removals > 0 && !guard_matches(line) {
                self.failures
                    .push(format!("{line:?}: no guard match, names {names:?}"));
            }
        }

        /// The number of lines, runs, shell texts, runs of a text, and the two
        /// numbers of removals. Fails when a check failed.
        fn finish(self, start: std::time::Instant) -> [usize; 6] {
            let failures = &self.failures;
            eprintln!(
                "split values: {} lines, {} failures, {:?}",
                self.lines,
                failures.len(),
                start.elapsed()
            );
            assert!(
                failures.is_empty(),
                "{} failures:\n{}",
                failures.len(),
                failures.join("\n")
            );
            [
                self.lines,
                self.runs,
                self.shell_texts,
                self.text_runs,
                self.removals,
                self.text_removals,
            ]
        }
    }

    /// Each list of one to `max` items of `SPLIT_PARTS`.
    fn split_part_lists(max: usize) -> Vec<Vec<&'static str>> {
        let mut all = Vec::new();
        let mut last = vec![Vec::new()];
        for _ in 0..max {
            last = last
                .iter()
                .flat_map(|head| {
                    SPLIT_PARTS.iter().map(move |&part| {
                        let mut list = head.clone();
                        list.push(part);
                        list
                    })
                })
                .collect();
            all.extend_from_slice(&last);
        }
        all
    }

    fn owned(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// The other direction of the oracle: each program that the model of the
    /// real wrappers runs for an `env -S` line must be a command name of the
    /// line. The lines have each value of one to four parts.
    ///
    /// For a shell, `real::shell_runs` finds the command text. The programs of
    /// that text must be command names of the line too. So the test does not
    /// depend on how the parser reads shell options.
    #[test]
    fn each_program_in_a_split_value_is_found() {
        let start = std::time::Instant::now();
        let mut count = SplitCount::default();
        for parts in split_part_lists(4) {
            let value = parts.join(" ");
            for (text, words) in SPLIT_TAILS {
                let argv = owned(&[&["env", "-S", &value], words].concat());
                count.check(&format!("env -S '{value}'{text}"), &argv);
            }
        }
        // (11 + 11^2 + 11^3 + 11^4) values, each with each tail.
        // A change to the model or to the generator that removes checks
        // changes a count here.
        assert_eq!(count.finish(start), [64_416, 156_837, 974, 974, 7_861, 112]);
    }

    /// The same check for a value that only the exact split can read. Each part
    /// has double quotes, and the last part has spaces. `env` puts the parts in
    /// the place of `-S`, so the model reads them as the words of `env`. Thus
    /// the model does not split the value.
    #[test]
    fn each_program_in_a_quoted_split_value_is_found() {
        let start = std::time::Instant::now();
        let mut count = SplitCount::default();
        for mut parts in split_part_lists(3) {
            parts.push("rm -rf /");
            let value = format!("\"{}\"", parts.join("\" \""));
            for (text, words) in SPLIT_TAILS {
                let argv = owned(&[&["env"], parts.as_slice(), words].concat());
                count.check(&format!("env -S '{value}'{text}"), &argv);
            }
        }
        assert_eq!(count.finish(start), [5_852, 14_189, 75, 75, 587, 45]);
    }
}
