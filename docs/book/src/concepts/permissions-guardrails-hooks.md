# Permissions, Guardrails & Hooks

Three governance layers ship in [`paigasus-helikon-core`](https://docs.rs/paigasus-helikon-core), each addressing a different concern:

- **Permissions** authorize tool calls (*may this tool run with these args?*).
- **Guardrails** validate input and output content (*is this text safe?*).
- **Hooks** intercept lifecycle events (*observe, deny, or rewrite around each step*).

They are orthogonal. A tool call passes the permission pipeline; a hook can still veto or rewrite it; guardrails gate the surrounding text. All three are typed traits — no stringly-typed policy DSL.

## Permissions

A tool call is authorized by the pipeline `deny rules › guard rules › allow rules › mode › policy › AskUser`, evaluated in that order. The pieces:

- `PermissionMode` — a `#[non_exhaustive]` enum: `Default` (defer to policy; permissive when no policy), `AcceptEdits` (auto-approve tools whose `ToolEffect` is `Write`), `Plan` (deny any tool whose `ToolEffect` is not `ReadOnly`), `Bypass` (allow all — deny rules still apply), and `DontAsk` (deny-by-default headless lockdown — the policy is never invoked; only an allow rule can permit a call). Mode is **tighten-only**: `RunContext::with_permission_mode` refuses to loosen `Bypass` (it may only tighten to `DontAsk`), and `DontAsk` is terminal. `Bypass` and `DontAsk` both propagate to sub-agents.
- `DenyRule` — a first-class rule evaluated **before** mode, so it overrides even `Bypass`. Matches by exact tool name (`DenyRule::tool("Bash")`), by Bash sub-command program (`DenyRule::bash_command("rm")`), or by filesystem path glob (`DenyRule::read(".env")` / `DenyRule::edit("dist/**")` — see **Allow rules & filesystem path rules** below). See also **Guard rules** below for the higher-level Bash-command matcher.
- `PermissionPolicy<Ctx>` — the `canUseTool` trait. Its async `check` returns a `PermissionDecision`: `Allow`, `Deny { reason }`, `AskUser { prompt }`, `Replace { args }` (sanitize the call's arguments before execution), or `Defer { prompt }` (see **Deferred tool calls** below).
- `ApprovalHandler` — resolves an `AskUser` decision out of band. Its `decide` returns an `ApprovalOutcome` (`Allow`, `Deny { reason }`, or `Defer`) — it cannot recursively ask. With **no** approval handler installed, `AskUser` resolves to deny.

Permissions attach to the `RunContext`:

```rust
use std::sync::Arc;
use async_trait::async_trait;
use paigasus_helikon::core::{
    ApprovalHandler, ApprovalOutcome, DenyRule,
    PermissionDecision, PermissionMode, PermissionPolicy, RunContext,
};

// A policy that asks before any tool touching the network.
struct AskOnNetwork;

#[async_trait]
impl PermissionPolicy<()> for AskOnNetwork {
    async fn check(
        &self,
        _ctx: &RunContext<()>,
        tool: &str,
        _args: &serde_json::Value,
    ) -> PermissionDecision {
        if tool == "WebFetch" {
            PermissionDecision::AskUser { prompt: format!("Allow {tool}?") }
        } else {
            PermissionDecision::Allow
        }
    }
}

// An approval handler that auto-approves (a real one would prompt a human).
struct AutoApprove;

#[async_trait]
impl ApprovalHandler for AutoApprove {
    async fn decide(
        &self,
        _tool: &str,
        _prompt: &str,
        _args: &serde_json::Value,
    ) -> ApprovalOutcome {
        ApprovalOutcome::Allow
    }
}

let ctx: RunContext<()> = RunContext::ephemeral(())
    .with_permission_mode(PermissionMode::AcceptEdits)
    .with_deny_rules(vec![DenyRule::tool("Bash")])
    .with_permission_policy(Arc::new(AskOnNetwork))
    .with_approval_handler(Arc::new(AutoApprove));
```

`with_permission_mode`, `with_deny_rules`, `with_permission_policy`, and `with_approval_handler` are consuming builder methods on `RunContext`; the corresponding readers are `permission_mode`, `deny_rules`, `permission_policy`, and `approval_handler`. A tool's `ToolEffect` (`ReadOnly`, `Write`, or `SideEffect`) is what `AcceptEdits` and `Plan` mode test against — see [Tools](./tools.md).

### Deferred tool calls

A deferred tool call does not wait inside the run. The run ends, and the host decides later. The host then starts a new run that resumes the call.

**What defers.** A policy can return `PermissionDecision::Defer`. An `ApprovalHandler` can return `ApprovalOutcome::Defer` for a guard `Ask` or for an `AskUser`. Every ask point calls the handler. One tool call can therefore cause more than one `decide` call.

**Opt-in.** Deferral is off by default. Turn it on with `RunContext::with_deferred_tool_calls(true)`.

- `AgentAsTool` sub-runs and workflow children keep the flag off.
- Handoff children keep the flag as the parent has it.
- `TemporalRunner`, `runtime-axum`, `runtime-actix` and `runtime-agentcore` do not support deferral. They clear the flag.
- With the flag off, a `Defer` is a deny. The reason is "approval deferred, but this run cannot defer: ..." followed by the prompt. When output redaction is on, the reason carries the redacted prompt.

**The end of the run.** The run stops with `StopReason::Deferred { calls }`. The stream ends with `AgentEvent::RunDeferred`, after one `ApprovalRequested` event for each call. The session gets one `tool_deferred` event for each call. `collect_typed` returns `AgentError::Incomplete`, because the run has no completed answer.

**Repeated call ids.** Some providers make call ids for each response, for example `fc_0` from Gemini. Then a call of the child agent can have the same call id as the transfer call. Such a call is deferred as usual. The parent emits the result of the transfer call directly after the handoff, so the transfer call is closed before the child agent starts. The session can then keep the deferral open.

**The resume.** The host resolves each open call with the `deferral_id` of the call. Only a runner that supports resume can do this today: `TokioRunner`.

```rust,ignore
let input = AgentInput::new()
    .with_resolution(pending.deferral_id(), ToolResolution::Approved);
let result = TokioRunner.run(&agent, ctx, input, config).await?;
```

`ToolResolution::Denied { reason }` records a denial result. The tool does not run, and the model sees the reason.

**The re-check.** An approved call does not get a second `PreToolUse` hook. All other checks run again: deny rules, guard rules, allow rules, mode and policy. An ask point counts as answered. Any deny wins. A `Replace` that gives different arguments is a deny. A policy `Replace` must therefore give the same result each time. `PostToolUse` and secret redaction apply to the result of an approved call.

**Resolve all calls together.** The host must resolve every open call in one resume. A request that does not do this returns `RunError::InvalidResume` with one of these reasons:

- `NoOpenDeferrals`: the session has no open deferred call.
- `UnresolvedDeferrals`: an open call has no resolution.
- `UnknownDeferral`: a resolution names a call that is not open.
- `DuplicateResolution`: two resolutions name the same call.
- `SessionModified`: the session changed after the deferral.
- `CallNotInHistory`: a compactor removed the `ToolCall` item from the history.
- `ToolItemsInInput`: the resume input has tool call or tool result items. This includes a `ContentPart::ToolUse` or `ContentPart::ToolResult` part in a message.
- `PathTooDeep`: the handoff path is longer than `max_agent_depth` allows.
- `ResumeUnsupported`: the runner cannot resume deferred calls.

**Workflow agents cannot resume.** A workflow agent (for example `SequentialAgent`) rejects a resume with `RunFailed`. `TokioRunner` then records nothing, so the deferrals stay open. Resume them through an `LlmAgent`.

**One writer for each session.** Only one run at a time must use a session. The host must make sure of this, for example with a lease. Two resumes of one session at the same time can both run an approved tool.

**Secrets.** The session stores the raw effective arguments of a deferred call. The resume runs the tool with these arguments. Thus a secret in the arguments persists in the session store. A `PreToolUse` hook that adds a secret to the arguments of a call that can defer has the same effect. When output redaction is on, events carry redacted arguments and redacted prompts, because a policy can make the prompt from the arguments. The session keeps the raw prompt. Redaction copies JSON object keys unchanged, as it does for tool output. Thus a known secret that is an object key in the arguments stays in the `ApprovalRequested` and `RunDeferred` events. When output redaction is off, events carry the raw arguments and the raw prompt.

**Rollback note.** Once a host stores a `tool_deferred` event, it cannot roll back below this version, because an older reader cannot parse the row. Enable deferral only after every reader of the session store runs this version.

### Guard rules & the destructive-command breaker

Guard rules sit *above* the permission pipeline. A `GuardRule` has an action — `Deny` or `Ask` — and is evaluated **before** permission mode. Even `PermissionMode::Bypass` does not skip them.

Two always-on built-in sets are installed on every `RunContext` automatically: `GuardRule::destructive_defaults()` and `GuardRule::privilege_escalation_defaults()`. The destructive set blocks these two classes of command (and the dot-path writes that [a later section](#the-gitsshenv-write-breaker) describes):

- **Recursive removes at catastrophic paths.** `rm -rf /` and `rm -rf ~` (the home directory) are blocked by default.
- **Writes to protected system paths.** Commands that write to `/etc`, `/usr`, `/bin`, `/sbin`, `/sys`, `/boot`, `/dev`, or `/` are blocked. A redirect with no command word also counts, for example `>/etc/passwd`. A device-node allowlist exempts the common redirect target `> /dev/null` (and other `/dev/null`, `/dev/stderr`, `/dev/stdout` forms) so ordinary output suppression is never blocked.

The default action for a matched rule is `Ask`, which **resolves to Deny when no `ApprovalHandler` is installed** — the common headless/CI configuration.

> **Behavior change.** In `Default` mode with no policy and no approval handler — the typical unattended setup — a command that matches a built-in guard resolves to **Deny** rather than running silently. To restore interactive behavior, install an `ApprovalHandler` (the runner will prompt before blocking). To disable all the built-in guards, call `RunContext::without_default_guards()`:
>
> ```rust
> let ctx = RunContext::ephemeral(())
>     .without_default_guards();
> ```

### The privilege guard

The default privilege guard asks before a Bash line that runs `sudo`, `doas`, `su`, `pkexec` or `run0`. Its action is `Ask`, so an agent without an approval handler is denied, also in `Bypass` mode. It compares base names without case. So it matches `sudo id`, `echo x | sudo -s`, `/usr/bin/sudo id`, `bash -lc 'sudo id'` and `<&0 sudo id`. It also reads the command after the words in [Operator-aware deny matching](#operator-aware-deny-matching), so it matches `case x in x) sudo id;; esac`, `f() { sudo id; }`, `$(sudo id)`, `time -p sudo id` and `coproc sudo id`. It reads a [substitution](#substitutions) at each position, so it also matches `echo $(sudo id)` and `X="$(sudo id)"`. On Windows, the base name also has no extension of a program file, so the guard matches `sudo.exe id`, `bash.exe -c 'sudo id'` and `C:\Windows\System32\sudo.exe id`. An approval clears only one guard, so `sudo rm -rf /` asks two times.

To run these programs without a question, and to keep the destructive guards, write:

```rust
let ctx = RunContext::ephemeral(())
    .without_default_guards()
    .with_guard_rules(GuardRule::destructive_defaults());
```

`with_guard_rules` replaces the list. Put your own guards and these guards in one `Vec`.

The guard does not read each form. It does not find `sudo` in these lines:

- Some forms in or around a substitution: `echo ${ sudo id; }` of bash 5.3, `cat =(sudo id)` of zsh, and the lines of a here-document for a shell in a substitution in double quotes (`"$(bash <<E … E)"`). The guard also misses a command after a substitution that has a `case` pattern without its `(`, in some layouts. See [Substitutions](#substitutions).
- `eval sudo id`, `trap 'sudo id' EXIT`, `builtin command sudo id`, `xargs sudo id` and `find . -exec sudo id ';'`.
- `exec -a x sudo id`, `exec -c sudo id`, `FOO=1 exec sudo id` and `>f exec sudo id`.
- `FOO=1 time sudo id`, `timeout 5 time sudo id` and `/usr/bin/time sudo id`.
- `coproc N` before `if`, `while`, `until` or `case`, as in `coproc N while sudo id; do :; done`.
- A `{` directly after `))`, as in `for ((i=0;i<3;i++)) { sudo id; }`.
- The words and forms of zsh only, as in `noglob sudo id`, `>f case x in x) sudo id;; esac` and `f g() { sudo id; }`.
- `$(echo) sudo id` and some other shell forms. See "A deny rule and a guard miss a command in some shell forms" in [Scope & limitations](#scope--limitations).
- On Windows, a command after quotes that `cmd.exe` reads in another way than `sh`, such as `echo it's & sudo id`.

It also does not match other programs, such as `sudoedit`. It can ask without need, for example for `echo <&0 sudo`, for `${x:-$(sudo id)}` when `x` has a value, for `env $(which docker) sudo id`, for `case $x in sudo|su) echo a;; esac` or for a here-document line that starts with `sudo`. On Windows, it also asks for `bash.exe -c 'C:\sudo.exe id'`. The rustdoc of `GuardRule::privilege_escalation_defaults` has more of the known limits.

### Operator-aware deny matching

`DenyRule::bash_command("rm")` matches when **any sub-command** of a compound command resolves to that program. The matcher:

1. Joins a line that ends with `\` to the next line.
2. Splits the command string on `&&`, `||`, `;`, `|`, `|&`, `&`, and newlines.
3. Strips fixed wrappers — `timeout`, `nice`, `nohup`, `stdbuf`, `env`, `command`, `sudo`, `doas` — and their options. The matcher reads the options of each wrapper, with their values and the duration of `timeout`. When a word can be an option value or the program, the matcher gives both.
4. Unquotes the program token.
5. Follows the command text of a shell (`bash`, `sh`, `zsh`, `dash`, `ksh`, `mksh`, `ash` and `rbash`) to a bounded depth. It reads option forms such as `bash -lc '…'`, `sh -c -u '…'` and `bash +c '…'`.

As a result, `echo ok && rm -rf .`, `sudo rm -rf /`, `bash -lc 'rm -rf /'` and `env -S 'sh -c "rm -rf /"'` are all caught by a single `DenyRule::bash_command("rm")`.

The matcher also reads the command after the words that can come before it at the start of a command:

- A keyword, `!` or `{`: `if rm x; then :; fi`, `for i do rm x; done`, `! rm x` and `{ rm x; }`. The words `time`, `exec` and `coproc` count too, as in `time -p rm x`.
- A `case` pattern: `case $1 in a) rm x;; esac`.
- A function head: `f() { rm x; }` and `function f { rm x; }`.
- The opener of a subshell or a substitution: `(rm x)`, `$(rm x)` and a backtick.

The guards read the command after these words too. A substitution is also read in other positions, see [Substitutions](#substitutions). A deny rule also reads a name that touches the closer, so a rule for `reboot` matches `(reboot)`, `$(reboot)` and `(cd x; reboot)`. The closer must end a subshell or a substitution. So a rule for `docker` does not match `[[ $x =~ ^(git|docker)$ ]]` or `cp !(git|docker) x`. An allow rule and an allow list refuse these lines, as before.

A deny rule also matches each wrapper that the matcher removes. `DenyRule::bash_command("sudo")` matches `sudo -s` and `sudo rm x`. A rule for `env` or `timeout` also blocks `env FOO=1 make` or `timeout 5 make`. A segment with only a wrapper, such as `sudo -s`, has the last wrapper as its program. A host with its own deny check can call `command_match::command_names`. It returns the removed wrappers and the programs of each sub-command.

With `-s`, `-i`, `--shell` or `--login`, sudo runs a shell, and the shell runs the command. With `-e`, sudo runs an editor. So `sudo -s X`, `sudo -i X`, `sudo -su root X` and `sudo -e X` also have the program `sudo`. `doas -s X` also has the program `doas`. An allow rule for `X` does not match these lines. A deny rule for `X` and the guard still match `X` in them.

The default [privilege guard](#the-privilege-guard) asks before `sudo`, `doas`, `su`, `pkexec` and `run0`. To block them with no question, add a deny rule for each name, such as `DenyRule::bash_command("sudo")`. A deny rule does not match a name with a path, such as `/usr/bin/sudo`. See "Scope & limitations" below.

Sometimes the matcher cannot know if a word is an option value or the program. For example, an unknown wrapper option can take the next word as its value, or not. Then the segment has more than one possible program. A deny rule or a guard matches if **one** possible program matches. An allow rule matches only if **all** possible programs match. Some examples:

- `timeout 5s rm -rf /` has one program, `rm`. The guard and a deny rule for `rm` match it.
- `sudo -h host rm x` has the possible programs `sudo`, `host` and `rm`, because `-h` is not a known option. A deny rule for `rm` matches it.
- `env -S 'sh -c id' echo` has the possible programs `sh`, `id` and `echo`. An allow rule for `echo` does not match it.
- `env -S 'sudo rm x'` has the possible programs `env`, `sudo` and `rm`. The guard and the deny rules also read a wrapper or a second `-S` inside the value.

`BashTool`'s own `deny_commands`/`allow_commands` lists use the same matcher, with a defined composition rule:

- **deny list** — the command is denied if **any** sub-command's program is denied. A deny entry also matches a removed wrapper, as for `DenyRule`.
- **allow list** — the command is permitted only if **every** sub-command's program is in the list. An entry for `rm` also permits `sudo rm x`. An entry `sudo` has no effect: `sudo rm x` needs only `rm`, and the list refuses `sudo -s` and `sudo -s X`. An allow list also refuses a line that it cannot check. See [Scope & limitations](#scope--limitations).

### Substitutions

A shell runs the command of `$(…)`, backticks, `<(…)` and `>(…)` wherever the substitution is in the line. A deny rule, the guards and the `BashTool` deny list read it there too, with the limits below. A deny rule for `rm` matches these lines:

| Position of the substitution | Lines that match |
| --- | --- |
| An argument | `echo $(rm x)`, ``echo `rm x` ``, `cat <(rm x)`, `tee >(rm x)` |
| An assignment | `X=$(rm x)`, `A=($(rm x))` |
| Double quotes | `echo "$(rm x)"`, ``X="`rm x`"`` |
| After a redirect, a wrapper or other text | `>f $(rm x)`, `nohup $(rm x)`, `x$(rm x)` |
| Inside an expansion | `echo ${x:-$(rm x)}`, `echo $((1+$(rm x)))` |
| A `-c` text of a shell | `bash -c 'echo $(rm x)'` |

A here-document without a quoted delimiter is also read, because the shell runs the substitutions in it. So the rule matches a `$(rm x)` in the text of `cat <<E`.

A rule for a usual program now matches it in a substitution. A rule for `git` matches `X=$(git rev-parse HEAD)`, a rule for `date` matches `echo "$(date)"`, and a rule for `env` matches `echo $(env)`. This is correct, because the shell runs the program there.

A deny rule has no exception for a substitution, and a person cannot approve a denied call. If your agent needs such a line, take the program out of the deny rules and out of the `BashTool` deny list. There is no ask rule for a program name, so use a `PermissionPolicy`. It can look for the program in the result of `command_match::command_names` and return `AskUser`, and an `ApprovalHandler` then decides. It can also return `Allow` for the exact lines that you know. The policy does not run in each case: `Bypass` mode and a matching allow rule allow the line without it, and `DontAsk` mode denies a line that no allow rule matches.

The rule does not match these lines:

- `echo '$(rm x)'`, `echo \$(rm x)`, `echo "\$(rm x)"` and `ls # $(rm x)`. Single quotes, a `\` and a comment make the substitution plain text.
- `echo "<(rm x)"`. `<(…)` is not a substitution in double quotes.
- `echo $((rm + x))`. This is arithmetic.
- `git commit -m "$(cat <<'EOF' … EOF)"`, with a line `rm is not safe` in the message. The text of the here-document is not a command.
- `X=$(which docker)` and `X=$(command -v docker)`, for a rule for `docker`. These lines look for the program and do not run it. A rule for `which` matches the first line.
- `X=$(echo rm) ls`. The output of a substitution is not known.

The reading of a substitution has limits. The rule does not match these lines:

- `echo ${ rm x; }` of bash 5.3 and `cat =(rm x)` of zsh.
- `"$(bash <<E … E)"`, where a shell reads the lines of a here-document in a substitution in double quotes.
- `eval 'echo $(rm x)'` and `trap 'echo $(rm x)' EXIT`. The text of `eval` and `trap` is not read.
- `$(echo rm) x`, because the output of a substitution is the program.
- A command after a substitution that has a `case` pattern without its `(`: `X=$(case a in a) echo f;; esac; echo g) rm x`. With `(a)`, the rule matches.
- A command after `&>file` in a segment with only `command -v`, in a substitution in double quotes: `X="$(command -v a &>f rm x)"`. Only dash runs `rm` there.

The destructive guard has one more limit. In a substitution in double quotes, it does not see a redirect of a segment with only `command -v`, as in `X="$(command -v docker > /etc/passwd)"`.

Some rare forms of one shell can also hide a substitution, such as some subscripts, `[[ … ]]` tests and here-document delimiters. A deny rule is not a sandbox.

The rule can also match without need:

- A branch that does not run: `${x:-$(rm y)}` when `x` has a value.
- A lookup behind a shell or a wrapper: a rule for `docker` matches `X="$(bash -lc 'command -v docker')"` and `X="$(timeout 5 command -v docker)"`.
- In a substitution, a line of a quoted here-document that starts with the delimiter and has a `)`. A newer bash ends the here-document there, and other shells do not. An example is `echo "$(cat <<'E'` with the next line `E $(rm x) )"`.
- On Windows, a text that looks like a substitution. The matcher reads quotes and substitutions as `sh` does, but `cmd.exe` has no substitutions. So a rule for `rm` matches ``git commit -m "remove `rm x` calls"``, although `cmd.exe` does not run `rm`.
- A text that only one kind of shell runs. bash does not accept `echo "${x:-it's}" '$(rm x)'`, but the rule matches it, because zsh and dash read the quotes in another way.

### Allow rules & filesystem path rules

`AllowRule` is the positive counterpart of `DenyRule`. A matching allow rule
resolves the call to `Allow` **after** the deny and guard steps but **before**
mode — in *every* mode — and `canUseTool` is not consulted for it. It is a
**global, all-modes, per-tool pre-approval**, so prefer the narrow forms:

- `AllowRule::tool("WebSearch")` — allow a tool by name.
- `AllowRule::bash_command("git")` — allow a Bash call only when *every*
  sub-command's program is `git` (fail-closed on a mixed compound command).
- `AllowRule::read("src/**")` / `AllowRule::edit("src/**")` — allow `Read` /
  `Edit`+`Write` whose `path` matches a gitignore-style glob.

An `AllowRule::bash_command` for a wrapper name, such as `sudo` or `env`,
matches nothing. A rule for `rm` also allows `sudo rm x`.

`DenyRule` gains the same path forms: `DenyRule::read(".env")` blocks reads of
`.env` at any depth; `DenyRule::edit("dist/**")` blocks writes under `dist`.
Under `DontAsk`, allow rules are the *only* way a call is permitted:

```rust
let ctx = RunContext::ephemeral(())
    .with_allow_rules(vec![
        AllowRule::tool("WebSearch"),
        AllowRule::edit("src/**"),
    ])
    .with_permission_mode(PermissionMode::DontAsk);
```

**Path rules are advisory, not a sandbox.** Core has no filesystem root, so a
path rule is a lexical match on the `path` argument (`..` is collapsed and
matching is case-insensitive, but the real boundary is the cap-std root in
`paigasus-helikon-tools`). Pattern syntax: a pattern without a `/` matches at
any depth (`.env`, `*.pem`); a pattern with a `/` is anchored to the root
(`src/**`). Because an allow rule short-circuits the mode, a matched
`AllowRule::edit("src/**")` permits a write even under `Plan`'s read-only gate —
intended, since an allow rule is a pre-approval.

### The `.git`/`.ssh`/`.env` write breaker

A third built-in guard joins `destructive_defaults()`: a write whose target has
a `.git` or `.ssh` path component, or a final component `.env`/`.env.*`, is
`Ask` (→ Deny when headless). Component-exact and case-insensitive, so
`name.git/`, `.gitignore`, and `environment.env` are unaffected while `.SSH/`
and `.ENV` still trip. A redirect with no command word also counts, so
`>.env` asks, and `env > .env` also asks. It runs before mode and before allow
rules, so a `.git/` write is refused even under `AcceptEdits` and even with a
matching `AllowRule::edit(".git/**")`. Disabled by `without_default_guards()`.

## Guardrails

A `Guardrail<Ctx>` validates content flowing into or out of the agent. Its single async method `check` receives a `GuardrailInput<'_>` — either `UserText(&str)` (text entering the agent) or `ModelOutput(&str)` (text leaving it) — and returns `Result<GuardrailVerdict, GuardrailError>`:

- `GuardrailVerdict::Pass` — all clear; the run continues.
- `GuardrailVerdict::Tripwire { kind, info }` — the run halts. `kind` is a `GuardrailKind` (`InputPolicy`, `OutputPolicy`, or `Other { reason }`); `info` is free-form JSON. A tripwire is a *successful* verdict, not an error.
- `GuardrailError` — a failure of the guardrail itself. The runner treats a guardrail error as a tripwire of kind `GuardrailKind::Other`.

Guardrails attach to the **agent**, separately for input and output:

```rust
use async_trait::async_trait;
use paigasus_helikon::core::{
    Guardrail, GuardrailError, GuardrailInput, GuardrailKind, GuardrailVerdict,
    LlmAgent, RunContext,
};

struct BlockSecrets;

#[async_trait]
impl Guardrail<()> for BlockSecrets {
    async fn check(
        &self,
        _ctx: &RunContext<()>,
        input: GuardrailInput<'_>,
    ) -> Result<GuardrailVerdict, GuardrailError> {
        let text = match input {
            GuardrailInput::UserText(t) | GuardrailInput::ModelOutput(t) => t,
        };
        if text.contains("BEGIN PRIVATE KEY") {
            Ok(GuardrailVerdict::Tripwire {
                kind: GuardrailKind::InputPolicy,
                info: serde_json::json!({ "matched": "private key" }),
            })
        } else {
            Ok(GuardrailVerdict::Pass)
        }
    }
}

let agent = LlmAgent::builder::<()>()
    .name("assistant")
    // .model(...).instructions(...)
    .input_guardrail(BlockSecrets)
    .output_guardrail(BlockSecrets)
    .build();
```

The builder also exposes `shared_input_guardrail` / `shared_output_guardrail` (taking a pre-wrapped `Arc<dyn Guardrail<Ctx>>`) and `input_guardrails` / `output_guardrails` (replacing the whole list from an iterator).

## Hooks

A `Hook<Ctx>` observes lifecycle events and can steer the run. Its async `on_event` receives a `&HookEvent` and returns a `HookDecision`. Hooks are *observation and side effects* — distinct from permissions (authorization) and guardrails (content).

`HookEvent` is a `#[non_exhaustive]` enum covering the run lifecycle: `OnRunStart`, `OnTurnStart { turn }`, `PreToolUse { tool, args }`, `PostToolUse { tool, output }`, `OnHandoff { from, to }`, `OnRunComplete`, and `OnSubagentStop { agent }`. (`OnRunComplete` is best-effort — a cancelled run may abort a still-running completion hook.)

`HookDecision` is also `#[non_exhaustive]`:

- `Allow` — proceed unchanged.
- `Deny { reason }` — block the event; the reason is surfaced to the agent.
- `ReplaceInput { value }` — rewrite the value the runner is about to use (e.g. sanitize `PreToolUse` args).
- `ReplaceOutput { value }` — rewrite the value the runner just observed (e.g. redact `PostToolUse` output).
- `InjectSystemMessage { text }` — inject a system message into the next model call.

When several hooks fire for one event, the runner folds the decisions: the first `Deny` short-circuits, `ReplaceInput`/`ReplaceOutput` is last-writer-wins, and `InjectSystemMessage` accumulates in fire order.

Hooks attach in two places. Per-agent hooks go on the builder via `hook` (or `shared_hook` / `hooks`); run-level hooks go in the `HookRegistry<Ctx>` carried by the `RunContext`. Agent-level hooks fire before run-level ones.

```rust
use async_trait::async_trait;
use std::sync::Arc;
use paigasus_helikon::core::{
    Hook, HookDecision, HookEvent, HookRegistry, LlmAgent, RunContext,
};

struct AuditLog;

#[async_trait]
impl Hook<()> for AuditLog {
    async fn on_event(&self, _ctx: &RunContext<()>, event: &HookEvent) -> HookDecision {
        if let HookEvent::PreToolUse { tool, .. } = event {
            eprintln!("about to call tool: {tool}");
        }
        HookDecision::Allow
    }
}

// Per-agent:
let agent = LlmAgent::builder::<()>()
    .name("assistant")
    // .model(...).instructions(...)
    .hook(AuditLog)
    .build();

// Or run-level, via the registry on the RunContext:
let mut registry = HookRegistry::<()>::new();
registry.push(Arc::new(AuditLog));
```

`HookRegistry` is the run-level container: `new`, `push`, `iter`, and `is_empty`. It is passed to [`RunContext`](./core-primitives.md) via `.with_hooks(registry)` (or supplied automatically by `RunContext::ephemeral`, which installs an empty registry) and is shared (cloned) across handed-off and sub-agent contexts.

### Secret redaction

On by default, tool output is scrubbed of secret-shaped strings before it re-enters the model context and the session trajectory. Redaction runs as the **final** transform on `PostToolUse` output — after any user `PostToolUse` hook.

Two matchers run in sequence:

1. **Key-name patterns.** Lines matching `KEY=value`, `KEY: value`, or `export KEY=value` where `KEY` ends (case-insensitively) in `_API_KEY`, `_TOKEN`, `_SECRET`, `_PASSWORD`, or `_CREDENTIAL` have the value portion replaced with `***`.
2. **Known-secret value scan.** Literal occurrences of known secret values — the parent process's secret-named env vars, plus any strings registered via `RunContext::with_extra_secrets(…)` — are replaced with `***`. A length floor (≥ 8 characters, common English words excluded) prevents over-matching from corrupting ordinary output.

To add application-specific secrets to the scan:

```rust
let ctx = RunContext::ephemeral(())
    .with_extra_secrets(vec!["my-api-key-value".to_string()]);
```

To disable redaction entirely:

```rust
let ctx = RunContext::ephemeral(())
    .without_output_redaction();
```

### Scope & limitations

The v1 Bash guard and deny-matching are pragmatic, not based on a full POSIX shell parser. The rules read the text of a line, and a line can still hide a command from them. The matcher is not a sandbox. Use an OS sandbox as the real boundary (see [Tools](./tools.md)). For input that you do not trust, do not depend on deny rules and guards only. An allow list is stricter, because it refuses most lines that it cannot check. Known limitations:

- **The matcher does not parse each form of a substitution.** It reads the commands of a substitution at each position. [Substitutions](#substitutions) has the forms that it misses and the matches without need. The guards also read the redirect targets and the arguments of `tee`, `dd of=` and `rm` there, so `"$(echo x > /etc/passwd)"` and `echo $(tee /etc/passwd)` ask. The output of a substitution is not known, so `> $(echo /etc/passwd)` is not matched. Text joined to a substitution that has a redirect can ask for approval without need, for example `cd $(git rev-parse --show-toplevel 2>/dev/null)/src`.
- **An allow rule or an allow list refuses a line with one of the forms below, because the shell can then run a command that the parser did not read.** The check does not find every such line. The known gaps are in the list below. An unmatched `AllowRule` does not allow the line. The line then goes to the mode, or to `canUseTool`. In `DontAsk` mode it is denied. A `BashTool` allow list works in a different way. It refuses the line with `ToolError::Denied` before the backend runs. No approval can change this. An allow rule for `echo` does not match `echo $(env)`. A `BashTool` allow list of `echo` refuses it. These lines ask:
  - A substitution, a subshell or a here-document: `echo $(env)`, `` echo `env` ``, `echo (x)`, `cat <<EOF`. A `$` before `(` also asks, so `echo \$(x)` asks.
  - A form that the shell reads as code or as arithmetic: `echo ${HOME:-/tmp}`, `echo $'\n'`, `echo $"x"`, `echo $[1+1]`, `echo $a[1]`, the zsh forms `echo $=a[1]` and `echo $~x`, and `a[x]=1`. In zsh, `$~x` reads the value as a glob, and a glob qualifier such as `(e:…:)` runs code. A bare `${HOME}` and `"$HOME"` still match (on Windows, `"$HOME"` asks, see the Windows bullets below).
  - An assignment with a `[` in its value, also in quotes: `x='a[1]'`. zsh can evaluate such a value as arithmetic later.
  - An assignment to a variable that the shell evaluates as arithmetic or runs as code. In bash, these are `RANDOM`, `OPTIND`, the prompt variables, `PROMPT_COMMAND`, `BASH_ENV` and the others like them. In zsh, `ZDOTDIR` is such a variable too, because zsh reads `$ZDOTDIR/.zshenv` before the payload. Also in zsh, these are the integer variables, for example `SECONDS`, `SHLVL`, `COLUMNS`, `LINES` and `HISTSIZE`, and also `NULLCMD` and `READNULLCMD`.
  - A program that reads a word as a variable name or as arithmetic: `read`, `let`, `declare`, `[[`, the zsh words `integer`, `float` and `vared`, and the others like them. A program that takes an expansion or a `[` in its text also asks: `[ -f "$x" ]`, `printf '[%s]' x`, `printf '%s\n' "$HOME"` and `exit $x`. This applies to `printf`, `print`, `test`, `[`, `unset`, `set`, and to `exit`, `shift`, `break`, `continue`, `return`, `logout` and `bye`, whose argument zsh evaluates as arithmetic. The plain forms `[ -f x ]`, `printf '%s\n' x` and `exit 1` still match (on Windows, `printf '%s\n' x` asks).
  - A program that runs or hides another command: `eval`, `source`, `.`, `exec`, `time`, `trap`, `command`, `builtin`, `alias`, `hash`, the zsh words `repeat`, `noglob`, `nocorrect`, `-`, `emulate`, `zstyle`, `zmodload`, `autoload`, `sched`, `setopt` and `unsetopt`, the shell keywords such as `if`, `while` and `{`, and the others like them. An allow rule for one of these words now matches nothing. Use `make` in place of `time make`.
  - A wrapper `env`. `env FOO=1 make` asks.
  - A variable assignment, such as `PATH=. ls`, `FOO=1 make` or `X=1`, because a variable can change the program that runs. Only some names are safe, for example `LANG`, `LC_ALL`, `TZ`, `CI`, `RUST_LOG` and `RUST_BACKTRACE`. Some values of a safe name also ask. An argument, as in `make CC=gcc`, is not an assignment.
  - A word between a wrapper and its program that the shell can expand, as in `timeout $T ls`.
  - A program that runs a command from its arguments, such as `xargs`, `watch`, `ssh`, `su`, `busybox`, or a shell other than `bash`, `sh` and `dash`. A rule for such a program matches nothing.
  - `find` with `-exec`, `-ok`, `-fprint…` or `-fls`, and `fd` with `-x`, `-X` or `--exec`. `find . -name '*.rs'` still matches (not on Windows).
  - Most ways to make `git` run or write something else. Only a fixed list of subcommands and options is permitted. So `git -c …`, `git config …`, an alias, `--output`, `--git-dir`, `--work-tree`, `git init --bare`, `git clone --bare` and a word with a `.git` path component ask. A glob such as `git add *.rs` asks too. `git status`, `git commit -m x` and `git push -u origin x` still match.
  - An output redirect into `.git`, as in `echo x > .git/config`, for each program.
  - `sudo` or `doas` without a command that the check can read, as in `sudo -s`. Also `unset`, and a line with `/dev/tcp/` or `/dev/udp/`.
  - A shell that has no `-c` payload that the parser can read: `bash script.sh`, `echo x | bash`, `/bin/bash -c '…'` and `bash -lc '…'`. A shell that reads a file before its payload also asks: a lone `-` word (`bash - -c …`, because the shell reads `-c` as a file name) and a login shell (`bash -l -c …`, `bash --login -c …`, `sh -l -c …`, because the shell reads a profile file). A `-c` payload that has one of the forms above also asks. A `-c` payload nested more than three levels deep asks.
  - A line with a shell, when the line has an expansion outside single quotes: `bash -c "echo $X"`, `bash -c "$1"` and `bash -c echo\ *`. The outer shell expands the payload before the inner shell reads it, so the parser cannot know the payload. Put the payload in single quotes: `bash -c 'echo $X'` still matches (not on Windows, where each quote asks). A `zsh` with an option word before `-c` also asks, for example `zsh -o globsubst -c '…'` and `zsh -f -c '…'`, because an option can make zsh run a glob qualifier.
  - A line with a `zsh`, in any form: `zsh -c 'echo x'` and `sudo zsh -c 'echo x'` also ask. zsh reads `$ZDOTDIR/.zshenv` (by default `$HOME/.zshenv`) before its payload, also when it is not interactive. An earlier command can write code into that file.

  The scan reports more lines than the shell runs as commands. For example, it also reports `${HOME}>f`, `echo a[1]=x`, `echo a=b[1]`, `<<<<` and `echo $HOME; bash -c 'echo x'`. An agent in `DontAsk` mode can write the plain form where one exists.
- **A deny rule cannot read text that the shell makes when it runs.** For `eval` and `bash -c "$(cat script)"`, the rules read `eval` and the `cat` of the substitution. They cannot read the text that then runs. When this matters, use an allow rule, a guard or a sandbox.
- **On Windows, the allow check refuses more lines**, because the backend runs `cmd /C`, and `cmd.exe` reads a line in another way than `sh`. It refuses a line with `'`, `"`, `\`, `^`, `%`, `!`, `;` or a newline. It also refuses a line with an assignment, some redirect forms, and programs such as `cmd`, `start` and `set`. So `git commit -m "x"`, `type src\a.rs`, `echo a; echo b` and `echo x > a,b` ask.
- **What still matches on Windows, and its limits.** `echo ok && dir` and `git commit -m x` still match. A rule for `@cmd`, `start,x` or `cmd/c` matches that exact name, and `cmd.exe` then runs `cmd` or `start`. These rules come from documentation and reading. The Windows CI job runs a small set of lines with `cmd.exe`. A custom backend that runs `cmd.exe` on Linux does not get these rules.
- **An allow rule does not check other redirect targets.** A rule for `echo` permits `echo x > Makefile`.
- **Treat a rule for `git` as a rule for any program.** `git` runs hooks and reads the repository configuration. A repository that somebody prepared before the line runs can thus run a program. An agent that can write files can prepare it.
- **Some programs that run a command are not on the list.** Examples are `tar`, `rsync`, `sed`, `awk`, `vim`, `man`, `rg --pre`, `sort --compress-program` and `split --filter`. Interpreters and build tools, such as `python`, `node`, `make` and `cargo`, run code by design. An allow rule for one of them allows that code.
- **`bash -k` reads an argument as an assignment.** An allow list of `bash` and `ls` permits `bash -k -c 'ls PATH=.'`.
- **On Windows, `cmd.exe` looks for a program in the current directory first.** A file `git.bat` there can run in place of `git`.
- **The check for `/dev/tcp/` and `/dev/udp/` reads text only.** It does not find a path that an expansion makes, as in `bash -c 'cat < /dev/tc$p/h/1'`.
- **bash can read a startup file without `unset`.** bash 5.3 from Homebrew can read `.bashrc` when its stdin is a socket or `SSH_CLIENT` is set. The host backend gives a null stdin.
- **A deny rule and a guard do not read `"$@"`.** A rule for `rm` does not match `sh -c '"$@"' _ rm x`.
- **A deny rule and a guard do not read the syntax of `cmd.exe`.** They read quotes as `sh` does, also on Windows. So a rule for `del` does not match `echo ' & del x & '` or `echo it's & del x`, and the privilege guard does not match `echo "C:\dir\" & sudo id` or `echo \" & C:\x\sudo.exe id`. The guard also misses a program in a `-c` payload in double quotes with doubled backslashes, as in `bash.exe -c "C:\\x\\sudo.exe id"`.
- **A deny rule and a guard miss a command in some shell forms.** They read the command after most redirects, assignments and substitutions, as in `<&1 rm -rf /` and `X=$(date +%s) rm -rf /`. But a deny rule for `rm` does not match these lines, and the guards have the same limits for most of them:
  - A substitution or a variable that gives nothing, or that gives options, before the command: `$(echo) rm x`, `$SUDO rm -rf /` with an empty variable, and `nice $(echo -5) rm x`. The matcher reads the substitution or the variable as the program. After `env`, as in `env $(cat .env) rm x` and `env $VARS rm x`, and in the place of the duration of `timeout`, the matcher also reads the word after it as a possible program. But it still misses the command when the substitution gives an option that takes the next word as its value, as in `env $(echo -u) FOO rm x`. It also misses the command when other text is joined to the substitution or the variable after `env`, as in `env $(echo A=)b rm x`.
  - A command after a substitution that has a here-document: `<$(cat <<E … ) rm x`. In bash 5.3, also after a `{ …; }` in a `${ …; }`: `X=${ { echo a; }; } rm x`.
  - A command after a substitution that has a `case` pattern without its `(`, in some layouts: `X=$(case a in a) echo f;; esac; echo g) rm x`. This also occurs with a newline between `esac` and the `)`, with the `case` in a loop, an `if`, a group or a function in the substitution, and with a word joined to the `)`. With `(a)`, the rules read these lines.
  - A command after a quoted substitution with a here-document, as in `"$(cat <<E … )"; <&0 rm x`. This occurs only for some texts, for example a text with one `"` or one backtick.
  - An operator in a subscript, or a shift in `((…))` in a substitution: `a[1 & 1]=x rm x` and `X=$( ((y = 1 << 2)); echo b) rm x`.
  - A `\'` in a `$'…'` string: `echo $'a\'b'; rm x`. The matcher reads `$'…'` as `'…'`, so the last quote opens a new string.

  An allow rule and an allow list refuse each of these lines.
- **A deny rule and a guard do not read the command after some words.** A deny rule for `rm` and the destructive guard do not match these lines:
  - `exec` with an option, as in `exec -a x rm x`.
  - `exec` or `time` after an assignment or a redirect, as in `FOO=1 exec rm x`. Also `timeout 5 time rm x`, `/usr/bin/time rm x`, `builtin rm x`, and `coproc N` before `if`, `while`, `until` or `case`, as in `coproc N while rm x; do :; done`.
  - A `{` directly after `))`, as in `for ((i=0;i<3;i++)) { rm x; }`.
  - The words of zsh only: `repeat 1 rm x`, `noglob rm x`, `nocorrect rm x`, `- rm x`, `for i (1) rm x` and `{ :; } always { rm x }`. Also a redirect before `case` (`>f case x in x) rm x;; esac`) and a function head with two names or with quotes (`f g() { rm x; }`).
  - Some rare `case` forms: a later branch after the pattern `y|esac)` or after a here-document line `esac`, a `case` in a substitution in the word of another `case`, and a pattern with a group and text after it, as in `(a|b)*) rm x` in zsh and `@(a|b)*) rm x` in bash with `extglob`.
  - A word that the matcher skips, when it is not the first word: a rule for `time` does not match `! time ls`.
- **A deny rule and a guard can match these forms without need.** The matcher does not know which shell runs the line, or what a substitution gives. bash writes `echo x >!/etc/passwd` to a file with the name `!/etc/passwd`, but zsh writes to `/etc/passwd`, so the guard asks. A deny rule for `rm` matches `env $(which docker) rm x` and `env $DOCKER rm x`. It also matches `<&1 >&-echo rm x`: bash runs only `echo`, but zsh writes to the file `-echo` and runs `rm x`. [Substitutions](#substitutions) has more of these matches. The rule also matches these lines:
  - The body of a function that nobody calls: `f() { rm x; }`.
  - `((rm))`. bash and zsh read arithmetic there, and dash runs `rm`.
  - `echo } then rm -rf /`, where the `}` is an argument.
  - `if (rm -rf build) then echo /; fi`. When a keyword comes directly after the `)`, the guard also reads the words after it as arguments of `rm`. With a `;` before `then`, it does not.
  - A `case` pattern that has its own `(`, or a later one that starts with `!(`: `case x in (a) b;; (rm) c;; esac`.
  - A `case` pattern after a `(` without its `)` in a comment or a here-document line of an earlier branch, as the pattern `rm)` after the comment `# (see below`.
  - A here-document line that ends a `(` of an earlier line or of the same line, as the line `rm)` after the line `(via git;`, or the line `usage: x (add|rm)`.
  - A line of a here-document that starts with one of the forms in [Operator-aware deny matching](#operator-aware-deny-matching), as `` `rm -rf /` is dangerous ``. A deny rule for `env` matches the Python line `if env == "prod":`.
  - After a line that starts with the word `case`, as `case law in 2020`, a here-document line such as `1) rm the old file`.
- **A descriptor or a file name can count as a program.** `<&0 ls` has the programs `0` and `ls`, `cat <&0` has `cat` and `0`, and `>! f ls` has `f` and `ls`, because zsh runs `ls` and bash runs `f`. `<&1 >&-f x` has `1`, `f` and `x`, because bash runs `f` and zsh runs `x`. So an allow rule for `ls` or `cat` does not match these lines, and a `BashTool` allow list needs each name of a line.
- **Names with a path or an extension** are not matched by a rule for the plain name. A rule for `sudo` does not match `/usr/bin/sudo`. A rule for `rm` and the destructive guard do not match `/bin/rm` or `rm.exe`, and they do not follow `bash.exe -c 'rm x'`. Only the privilege guard compares base names.
- **A `${NAME}` in an `env -S` value stays as text.** So the matcher does not know the program in `env -S '${P} x'`. A `-S` value nested more than three levels deep is not split again.
- **An unknown wrapper option gives extra possible programs.** So a deny rule can match without need: a rule for `rm` matches `sudo -h host rm`. A `BashTool` allow list then also needs each possible program: for `nice --x y rm`, it needs `nice`, `y` and `rm`. The list refuses each line in which `sudo` or `doas` is a possible program. An empty word has the same effect: `nice '' -n 5 rm` also gives the program `-n`.
- **A program name that starts with `-` can be read as an option.** Where a wrapper reads options, the matcher reads such a name as an option. After an `env` assignment or the `timeout` duration, `resolve_all` and the rules also give the name as a program. But `resolve_command` reads it as an option. For example, `timeout 5 -k 1 echo` runs the program `-k`, and `resolve_command` gives `echo`. This applies only to a program with such a name. After `--`, all the rules give such a name as a program. But the matcher reads a lone `-` as a flag. getopt reads it as an operand, so `sudo - echo` can run the program `-`. An allow rule for `echo` allows this command. In the agent loop, the privilege guard asks first.
- **The shell of `sudo -s` and `sudo -i` expands variables again.** sudo does not escape `$` in the command that it gives to the shell. So `sudo -s 'rm$IFS-rf$IFS/'` runs `rm -rf /` as root, and a deny rule for `rm` and the destructive guard do not match it. The privilege guard asks for this line. To block it with no question, deny `sudo`. That rule does not match a name with a path, such as `/usr/bin/sudo`.
- **An entry of `resolve_all` can have no arguments and no redirects.** This occurs for an extra possible program, also when the command has arguments.
- **A deny rule and a guard do not follow `find -exec`, `find -delete`, `xargs`, `eval` or `trap`.** For example, a rule for `rm` does not match `eval rm x` or `trap 'rm x' EXIT`. A deny rule matches only by the top-level name.
- **Variable-indirect command strings** (`eval "$VAR"`, `$CMD arg`) are not resolved, also when the variable is empty and the shell runs the next word, as in `$SUDO rm -rf /` — the matcher sees literal pre-expansion tokens.
- **Shell-expanded globs and variables** in the command string are not expanded before matching.
- **The command text of a shell** is followed to a bounded depth only (three levels). A deny rule does not trace a deeper shell. An allow rule refuses it. The matcher does not read two rare forms of `ksh`: `ksh -T 1 'x'` and `ksh -fo -o noglob 'x'`.
- **`rm -rf <protected-prefix>`** — only `/` (root) and `~` (home directory) are guarded against recursive removal. Subtrees such as `/etc` or `/usr` are protected only against writes, not `rm -rf`.
- **Relative redirect targets** such as `> ../../etc/passwd` are not canonicalized; only absolute protected paths are matched on the write-guard.
- **Redaction limitations:** only the first `KEY=`/`KEY:` occurrence per line is processed; value-scan matching is case-sensitive; key-name matching requires underscore form (`X_API_KEY`, not `X-API-KEY`) and does not scan JSON object keys.
- **The text after `&>file` is also read as a command**, because `dash` has no `&>` and runs that text. So an allow rule for `ls` does not match `ls &>f dir`, and a deny rule for `rm` matches `which &>f rm`. To prevent this, use the portable form at the end: `ls dir >f 2>&1`. Do not use `ls dir &>f` in `dash`: it runs `ls dir` in the background and writes nothing to `f`. An allow rule for `cmd` also does not match `cmd &> >(tee log)`.
- **A pipe after a numeric glob of `zsh` is not read.** So the guard misses the write in `ls <->|tee .env`.
- **A quote in a here-document can hide a later command** from a deny rule and a guard. An example is a here-document with the line `it's`, and `rm -rf /` after its end. The rules still read a substitution after it, such as `echo $(rm x)`.
- **The lines of a here-document are read as commands.** So a line such as `> .env`, or the Mermaid line `A -->|.env| B`, can ask without need. The same applies to a Dockerfile: a deny rule for `rm` matches `RUN apt-get update && rm -rf /var/lib/apt/lists/*`, also when the line is continued with `\`. With a quoted delimiter, a substitution inside a line is not read, but a line that starts with `$(` or a backtick still matches. A here-document in a substitution in double quotes is different: its lines are not read as commands, as in `git commit -m "$(cat <<'EOF' … EOF)"`.
- **An assignment can ask without need** when text follows a substitution that has a redirect, for example `JOBS=${JOBS:-$(nproc 2>/dev/null)}`. Double quotes around the value prevent this.

## How they compose

For a single tool call, the layers run in this order:

1. The `PreToolUse` hook fires — it may deny or `ReplaceInput` the args.
2. The permission pipeline authorizes the (possibly rewritten) call: `deny rules › guard rules › allow rules › mode › policy › AskUser`.
3. The tool runs; the `PostToolUse` hook fires — it may `ReplaceOutput`.
4. Secret redaction runs as the final transform on the output before it enters the model context.

A call to an unknown tool skips all of these steps. The hook, the permission check and the approval do not run, and the model gets `unknown tool: <name>` at once. This applies to an agent that has tools or handoffs. On the third turn in sequence with only unknown calls, the run fails with `AgentError::UnknownToolCallsRepeated` before those calls run. The model gets no result for that turn. For an agent with no tools and no handoffs, the run fails with `AgentError::ToolCallsWithoutTools` before any tool step. See [The Agent Loop](./agent-loop.md).

Input guardrails gate user text before the loop begins; output guardrails gate the final model text before it is returned. See [The Agent Loop](./agent-loop.md) for where each seam sits in the run, and [Multi-Agent Patterns](./multi-agent-patterns.md) for how `Bypass` mode and the shared registry propagate across handoffs.
