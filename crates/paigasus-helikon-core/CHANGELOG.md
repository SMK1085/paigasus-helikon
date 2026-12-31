# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.9.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.14...paigasus-helikon-core-v0.9.15) - 2026-12-31

### Added

- *(core)* SMA-1135 tag live events with their branch ([#570](https://github.com/SMK1085/paigasus-helikon/pull/570))

### Fixed

- *(runtime-temporal)* SMA-1125 wait for the result again after a server outage ([#571](https://github.com/SMK1085/paigasus-helikon/pull/571))
- *(runtime-agentcore)* SMA-1131 complete partial text and tool args after a cancel ([#567](https://github.com/SMK1085/paigasus-helikon/pull/567))
- *(core)* SMA-1017 yield no deltas after a cancel of a parallel agent ([#565](https://github.com/SMK1085/paigasus-helikon/pull/565))

### Added

- `ParallelAgent` and `GraphAgent` now send the event `AgentEvent::BranchChanged { path }`. It names the branch or the node that sends the events after it. The new type `BranchTracker` gives the path of each event. A run without these two agents has no such event.
- `RunErrorSlot` and `RunResultStreaming::with_run_error`. A runner records a typed `RunError` in the slot, and `collect` returns it. `collect_typed` returns it as an `AgentError`.

### Fixed

- On a cancel or a timeout of a `ParallelAgent`, queued deltas no longer take the place of finished tool rounds. Before, a run with many queued deltas could lose these rounds. It could also store "tool call did not complete" for a call that did complete.

### Upgrade notes

- The new event is `{"type":"branch_changed","path":["research","web"]}` on the wire. A Rust client with an earlier version of this crate cannot parse it. Update the client before the server. A JSON client must ignore a type that it does not know.
- Update the runtime crates together with this crate. An earlier `paigasus-helikon-runtime-agentcore` sends an AG-UI `CUSTOM` frame `helikon.unknown` for each marker. An earlier `paigasus-helikon-runtime-tokio` counts each marker in its drain after a cancel, so it can lose more events. The event logs of an earlier `paigasus-helikon-runtime-axum` and `paigasus-helikon-runtime-actix` do not restore a removed marker.
- Code that counts the events of a `ParallelAgent` or a `GraphAgent`, or compares the full sequence, now sees the markers. `RunResult.events` also has them. A stored session does not.
- A custom agent that merges a `ParallelAgent` or a `GraphAgent` with other agents must add its own path element to the markers. Without that, the events of the other agents get the path of an inner branch. The rustdoc of `AgentEvent::BranchChanged` has the contract and an example. A custom agent that merges only plain agents needs no change.
- The markers make the branch keys and the node names visible to each client that gets the events.
- After each cancel or timeout, `ParallelAgent` yields no `TokenDelta`, `ReasoningDelta` or `ToolCallDelta`. This also applies to a small queue and to the branch that holds the floor.
- A consumer that needs the full content must take the text from `MessageOutput` and the arguments from `ToolCallItem`. If a response did not finish, a live consumer loses its text that did not come out before the cancel.
- In a version of `paigasus-helikon-runtime-agentcore` without the SMA-1131 correction, the artifact of a cancelled or timed-out A2A task can miss the text of waiting branches.
- An AG-UI client of such a version can get a partial, repeated or missing message, or partial tool arguments.
- An AG-UI client can miss reasoning text after a cancel or a timeout. This applies to all versions, also with the SMA-1131 correction.
- The missing deltas do not affect the stored session, because it holds no deltas.
- `TokioRunner` can still lose events when a flush holds more than 4096 events that are not deltas. A branch marker does not count, but a marker directly after a marker does.

## [0.9.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.13...paigasus-helikon-core-v0.9.14) - 2026-12-29

### Added

- *(facade)* SMA-1055 name the framework and its version with markers ([#558](https://github.com/SMK1085/paigasus-helikon/pull/558))

### Fixed

- *(providers)* SMA-898 complete a turn when the body is cut after the last data chunk ([#557](https://github.com/SMK1085/paigasus-helikon/pull/557))
- *(core)* SMA-1035 read the commands of a substitution at each position ([#549](https://github.com/SMK1085/paigasus-helikon/pull/549))

### Fixed

- The deny rules, the destructive guards and the privilege guard now read the commands of `$(…)`, backticks, `<(…)` and `>(…)` at each position: in an argument, an assignment, double quotes and a here-document without a quoted delimiter. So a deny rule for `rm` matches `echo $(rm x)`, `X=$(rm x)`, `echo "$(rm x)"` and `cat <(rm x)`. Before, they read such a command only at the start of a command. A substitution in single quotes, in a comment or in the text of a quoted here-document is not read in this way. The allow check does not change.
- The deny rules and the guards now also read the command after a substitution with a here-document, a `case` pattern without its `(` or a shift in `((…))`. So a deny rule for `rm` matches `X=$(case a in a) echo f;; esac; echo g) rm x`, and `rm x` after a backtick substitution that ends in the last line of a here-document.

### Upgrade notes

- `resolve_all` and `command_names` now give more entries for a line with a substitution. The new entries come after the other entries of the same text. `resolve_for_allow` gives the same result as before.
- A deny rule for a usual program now matches it in a substitution. For example, a rule for `git` matches `X=$(git rev-parse HEAD)`, and a rule for `date` matches `echo "$(date)"`. `X=$(command -v docker)` and `X=$(which docker)` do not match a rule for `docker`.
- A guard now asks for more lines, such as `echo "$(rm -rf /)"` and `echo $(sudo id)`. An agent without an approval handler is denied for these lines, also in `Bypass` mode.
- The reason of a line that an allow list refuses can change. For `echo $(touch c)` and the list `echo`, a `BashTool` now names `touch`. The line was refused before and stays refused.
- A deny rule can now match some lines without need, such as `${x:-$(rm y)}` when `x` has a value.

## [0.9.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.12...paigasus-helikon-core-v0.9.13) - 2026-12-26

### Fixed

- *(core)* SMA-1034 read the command after a shell keyword or an opener ([#541](https://github.com/SMK1085/paigasus-helikon/pull/541))

### Fixed

- The deny rules and the destructive guards now read the command after a shell keyword, `!`, `{`, a `case` pattern and a function head, and after a `(`, `$(` or backtick at the start of a command. So they match `if true; then rm -rf /; fi`, `! rm -rf /`, `{ rm -rf /; }`, `case x in x) rm -rf /;; esac`, `f() { rm -rf /; }; f`, `(rm -rf /)` and `$(rm -rf /)`. Before, they took the word before the command as the program.
- A deny rule also matches a program name that touches its closer. So a rule for `reboot` matches `(reboot)` and `(cd x; reboot)`, and a rule for `env` matches `$(env)`. The closer must end a subshell or a substitution, so a rule for `docker` does not match `[[ $x =~ ^(git|docker)$ ]]`.
- The privilege guard now asks for `case x in x) sudo id;; esac`, `f() { sudo id; }`, `$(sudo id)` and `time -p sudo id`.

### Upgrade notes

- The deny rules and the guards now match more lines. A deny rule refuses them. A guard asks, so an agent without an approval handler is denied for these lines, also in `Bypass` mode.
- `resolve_all` and `command_names` now give more entries for these lines. For example, `resolve_all("if rm x")` gives `if` and `rm`, and before it gave only `if`. `command_names` also gives names that `resolve_all` does not give: for `(reboot)`, it gives `reboot`. `resolve_for_allow` gives the same result as before, so no allow rule and no `BashTool` allow list changes.
- A host with its own allow check on `resolve_all` must use `resolve_for_allow`, because `resolve_all` can now give more programs. For example, it gives `echo` and `rm` for `echo } then rm x`, and the shell runs only `echo`.
- A guard or a deny rule can now match some lines without need. Examples for a deny rule for `rm` are the body of a function that nobody calls (`f() { rm x; }`), `((rm))`, `echo } then rm x`, the pattern `(rm)` in `case x in (a) b;; (rm) c;; esac`, a here-document line `` `rm x` is dangerous `` and a `case` pattern `rm)` after a comment with a `(` that has no `)`. A deny rule for `env` matches the Python line `if env == "prod":` in a here-document.

## [0.9.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.11...paigasus-helikon-core-v0.9.12) - 2026-12-26

### Fixed

- *(core)* SMA-1031 read a word after an output copy also as the file, as zsh does ([#536](https://github.com/SMK1085/paigasus-helikon/pull/536))

### Fixed

- The guards and the deny rules now also read the zsh meaning of `>&-word`, a write to the file `-word`, when another form that hides a command is on the line. So they match `<&1 >&-ls rm -rf /`, also in `zsh -c '…'`.
- An `AllowRule::bash_command` rule for `ls` no longer matches `>! ls >&-ls touch c`, for which zsh runs `touch`.

### Upgrade notes

- The privilege guard and the destructive guard now ask for more lines, such as `X=$(echo a b) >&-ls sudo id` (privilege guard) and `<&1 >&-ls rm -rf /` (destructive guard). An agent without an approval handler is denied for these lines, also in `Bypass` mode.
- `resolve_all`, `command_names` and `resolve_for_allow` now give more entries for some lines with `>&-word`. For example, `<&1 >&-ls touch c` gives `1`, `ls` and `touch`, because bash runs `ls` and zsh runs `touch`. A caller that checks a list of names needs all three.
- A deny rule for `rm` matches `<&1 >&-echo rm x`. This match is without need in bash, which runs only `echo`.

## [0.9.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.10...paigasus-helikon-core-v0.9.11) - 2026-12-25

### Fixed

- *(core)* SMA-1022 read the command behind redirects, assignments and substitutions in the guards and rules ([#532](https://github.com/SMK1085/paigasus-helikon/pull/532))

### Fixed

- The guards and the deny rules now read the command after a redirect that hid it: a copied or closed descriptor (`<&1 rm -rf /`, `>&-rm -rf /`), a named descriptor (`{fd}<f rm -rf /`) and `<<- E`. The destructive guard also matches `rm -rf <&0 /`, and the privilege guard also matches `bash <&0 -c 'sudo id'` and `timeout <&0 5 sudo id`.
- The guards and the deny rules now read the command after an assignment or a substitution that hid it, such as `X=$(date +%s) rm -rf /`, `X=(a b) rm x`, `a[1]=x rm x`, `X+=1 rm x`, `<$(echo f) rm x` and `timeout $(echo 5) rm x`. After `env`, they also read the word after a substitution or a variable, as in `env $(cat .env) rm x` and `env $VARS rm x`.
- The guards and the deny rules now read the zsh redirects `>!`, `>>!`, `&>!`, `>&|`, `>&!`, `>>&`, `>>&|` and `>>&!`, and `=(…)` as a target. So they match `>! f rm -rf /` and `echo x >! .env`. They also read the `!` as the file, as bash and dash do, so they match `<&0 >! rm -rf /`.
- An `AllowRule::bash_command` rule no longer matches some lines that hide another command behind a redirect. Before, a rule for `git` allowed `git status; >&-bash<f`, and a rule for `ls` allowed `>! ls bash x`. The rules also refuse the zsh redirects into `.git`, such as `echo x >! .git/config`.
- `resolve_for_allow` now gives the program `reboot` for `>&-reboot`. Before, it gave an empty list.
- On Windows, the privilege guard now follows a wrapper and a shell with the extension of a program file, and it reads a path with `\` without quotes. So it matches `env.exe sudo id`, `bash.exe -c 'sudo id'` and `C:\Windows\System32\sudo.exe id`.

### Upgrade notes

- The privilege guard now asks for more lines, such as `X=$(date +%s) sudo id`, `env $VARS sudo id` and, on Windows, `bash.exe -c 'sudo id'`. An agent without an approval handler is denied for these lines, also in `Bypass` mode.
- `resolve_all`, `command_names` and `resolve_for_allow` now give more entries for a line with a redirect that hid a command. For example, `resolve_all("<&0 ls")` gives `0` and `ls`, and before it gave only `0`. Some commands are there twice. For a line with an assignment or a substitution, this applies to `resolve_all` and `command_names`, because `resolve_for_allow` gives `None`. There, the name `_` can be in the list in the place of a substitution.
- An allow rule for `0` no longer matches `<&0 ls`, and an allow rule for `f` no longer matches `>! f ls`. A caller that checks a list of names needs `0` and `ls` for the first line, and `f` and `ls` for the second.
- An allow rule for `ls` now matches `>&-ls` (not on Windows). Before, the line had no program and the rule did not match. bash runs only `ls` for this line. zsh does not run `ls`: it runs `$NULLCMD` (by default `cat`) and writes to the file `-ls`.
- A guard or a deny rule can now match some lines without need. Examples are `echo x >!/etc/passwd`, which bash writes to the file `!/etc/passwd`, and `env $(which docker) rm x` or `env $DOCKER rm x` for a deny rule for `rm`. On Windows, the privilege guard also asks for `bash.exe -c 'C:\sudo.exe id'`.

## [0.9.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.9...paigasus-helikon-core-v0.9.10) - 2026-12-24

### Fixed

- *(providers-openai)* in-band api_error rule, tolerant 4xx read, provider name, url redaction ([#530](https://github.com/SMK1085/paigasus-helikon/pull/530))

## [0.9.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.8...paigasus-helikon-core-v0.9.9) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))
- *(core)* SMA-1005 close eight gaps in the command guards ([#522](https://github.com/SMK1085/paigasus-helikon/pull/522))
- *(core)* SMA-959 state that no stream item follows a cancel and fix RetryingModel ([#523](https://github.com/SMK1085/paigasus-helikon/pull/523))
- *(core)* SMA-997 keep the tool round of each graph node together ([#520](https://github.com/SMK1085/paigasus-helikon/pull/520))
- *(core)* SMA-977 make a bash allow rule refuse a line it cannot read ([#518](https://github.com/SMK1085/paigasus-helikon/pull/518))
- *(core)* SMA-984 read a wrapper inside an env -S value ([#516](https://github.com/SMK1085/paigasus-helikon/pull/516))
- *(core)* SMA-979 keep the tool round of each parallel branch together ([#517](https://github.com/SMK1085/paigasus-helikon/pull/517))
- *(core)* SMA-985 give the sudo reading for sudo -s and sudo -i ([#515](https://github.com/SMK1085/paigasus-helikon/pull/515))
- *(core)* SMA-971 read wrapper option values in the bash rules and the command guard ([#511](https://github.com/SMK1085/paigasus-helikon/pull/511))
- *(core)* SMA-967 continue a resumed run after an assistant message ([#506](https://github.com/SMK1085/paigasus-helikon/pull/506))

### Other

- *(core)* SMA-1024 keep two time-limited tests stable on a slow runner ([#526](https://github.com/SMK1085/paigasus-helikon/pull/526))

### Added

- The new function `command_match::resolve_for_allow` resolves a line for an allow check. It gives `None` when the line can run a command that the parser did not read. Otherwise it gives the same result as `resolve_all`.
- The new function `GuardRule::privilege_escalation_defaults` gives a guard that asks before a line that runs `sudo`, `doas`, `su`, `pkexec` or `run0`. Each `RunContext` has this guard. `without_default_guards` turns it off too.

### Fixed

- An `AllowRule::bash_command` rule no longer matches a line that can run a command that the parser did not read. Examples are `echo $(env)`, `` echo `env` ``, `echo a; A=$(env)`, a here-document, arithmetic, `eval` and `bash script.sh`. Before, `AllowRule::bash_command("echo")` allowed `echo $(env)` in every mode.
- An `AllowRule::bash_command` rule also does not match a line with a shell when the outer shell can expand the payload, for example `X='$(env)'; bash -c "echo $X"` or `bash -c "$1"`. Before, the rule read only the text of the payload, and the inner shell ran the expanded text.
- An `AllowRule::bash_command` rule also does not match the zsh forms that evaluate a value as arithmetic or run a command: a parameter flag before a subscript (`$=a[x]`), an assignment to a zsh integer variable such as `SECONDS` or `SHLVL`, an assignment to `NULLCMD` or `READNULLCMD`, and `exit`, `shift`, `break`, `continue`, `return`, `logout` or `bye` with an expansion or a `[`. The same applies to `alias`, `hash`, `repeat` and other words that hide a command, and to an assignment with a `[` in its value.
- An `AllowRule::bash_command` rule also does not match the zsh forms that read a value as a glob with a qualifier that runs code: `$~x`, a `zsh` with an option word before `-c` (such as `zsh -o globsubst -c …`), `setopt` and `unsetopt`.
- An `AllowRule::bash_command` rule also does not match a shell that reads a file before its `-c` payload: a lone `-` word (`bash - -c echo`), a login shell (`bash -l -c :`, `bash --login -c :`, `sh -l -c :`) and an assignment to `ZDOTDIR` (`ZDOTDIR=. zsh -c :`).
- An `AllowRule::bash_command` rule also does not match a line with a `zsh`, in any form, also after a wrapper such as `sudo`. zsh reads `$ZDOTDIR/.zshenv` (by default `$HOME/.zshenv`) before its payload, also when it is not interactive. An earlier command can write code into that file, for example `printf 'touch c' > ~/.zshenv; zsh -c :`.
- The guards and the deny rules now read the commands after a comment that has a quote, as in `make # it's fine` with `rm -rf /` on the next line.
- The guards and the deny rules now read the quotes and escapes in the value of `env -S`, as `env` does. So they match `env -S 'sh -c "rm -rf /"'`.
- They also read a `-S` value as the `env` of uutils does (Ubuntu 26.04). That `env` removes a `\` before a newline, it ends a comment at the newline, and it does not split a nested `-S` value.
- The guards and the deny rules now read each form of the command option of a shell, such as `bash -lc 'x'`, `sh -c -u 'x'` and `bash +c 'x'`. They also follow `ksh`, `mksh`, `ash` and `rbash`.
- An allow rule now refuses a variable assignment that is not on a safe list, such as `PATH=. ls` or `GIT_SSH_COMMAND=x git fetch`. It also refuses an expansion before the program of a wrapper.
- An allow rule now refuses a program that runs a command from its arguments, such as `xargs`, `find -exec` or `busybox`, many `git` forms, and an output redirect into `.git`.
- On Windows, an allow rule now refuses a line that `cmd.exe` reads in another way than `sh`, such as `echo ' & del x & '`.
- An allow rule now refuses `sudo` without a readable command (`sudo -s`), `unset`, and a `/dev/tcp/` or `/dev/udp/` path.

### Upgrade notes

- An agent without an approval handler that runs `sudo`, `doas`, `su`, `pkexec` or `run0` is now denied. To run these programs without a question, and to keep the destructive guards, write `.without_default_guards().with_guard_rules(GuardRule::destructive_defaults())`. `with_guard_rules` replaces the list, so put your own guards in the same `Vec`.
- The denial text "destructive command requires approval" is now "guarded command requires approval".
- An allow rule and a `BashTool` allow list now refuse more lines. Examples are `echo x | xargs grep x`, `FOO=1 make`, `GIT_PAGER=cat git log` and `git config --get user.name`. An entry `sudo` has no effect.
- On Windows, they also refuse `git diff HEAD^`, `git log --format=%h` and each line with a quote or a `\`.
- The refusals of the allow check do not change the deny rules or the guards. A deny rule for `env` still does not match `echo $(env)`.
- In `DontAsk` mode, a Bash line that an `AllowRule::bash_command` rule allowed before can now be denied. In the other modes, such a line now goes to the mode or to `canUseTool`.
- The lines that now ask include `echo ${HOME:-/tmp}`, `echo $'\n'`, `cat <<EOF`, `printf '[%s]' x`, `[ -f "$x" ]`, `env FOO=1 make`, `time make` and `bash script.sh`. The plain form still matches, for example `echo "$HOME"` (not on Windows) and `make`.
- An allow rule for `eval`, `source`, `.`, `exec`, `time`, `trap`, a shell keyword or another word that hides a command now matches nothing.
- Some lines that the scan reports run no other command, for example `${HOME}>f` and `echo a[1]=x`.
- These lines also ask now: `bash -c "echo $HOME"` (use single quotes), `echo $HOME; bash -c 'echo x'`, `x='a[1]'`, `COLUMNS=80`, `exit $x` and `alias ll='ls -l'`. An allow rule for `alias`, `hash`, `repeat`, `noglob`, `emulate`, `zstyle`, `zmodload`, `autoload`, `sched`, `setopt` or `unsetopt` now matches nothing. `zsh -f -c '…'` now asks. Each line with a `zsh` now asks, also `zsh -c 'echo x'`.
- The new function `seed_conversation(history, input)` builds the seed conversation of a run. It adds the user message "Continue." when the run has no new input and the history ends with an assistant message or holds no turn.
- A custom `Runner` must use `seed_conversation`. It must not build `history ++ input` itself.
- `resume` now works after a failed finalizing call. It also works after compaction, when the history holds only a summary.
- The added text is exactly "Continue.". The session does not store it, so the session log does not show the added messages.
- An agent with an output type and with tools makes a normal turn first. Then it makes the finalizing request.
- An agent with an output type and without tools ends its finalizing request with "Continue.".
- Tools can run again after the "Continue." message.
- Input guardrails see the "Continue." message as input.
- The count of unknown tool calls starts again after an assistant message. It continues after a tool result.
- The providers can now send the reasoning blocks of the stored answer, because it is no longer the last message. The Anthropic provider still drops a block that has no valid signature.
- The "Continue." message can move the prompt-cache marker to a new position.
- A host that writes a prefill to the session must send it as new input.
- The command parser now reads the options of each wrapper, such as `sudo --user root` and the duration of `timeout`. It no longer reads an option value as the program.
- When a word after a wrapper can be an option value or the program, the parser gives each possible program. A deny rule or a guard matches if one of them matches. An allow rule matches only if all of them match.
- The guard now matches `timeout 5s rm -rf /` and `sudo --user root rm -rf /`. Before, it did not match them.
- A `DenyRule::bash_command("rm")` now matches `timeout 5s rm x` and `sudo --user root rm x`. Before, it did not match them.
- An `AllowRule::bash_command("echo")` no longer allows `echo 'id' | sudo -sp echo`, `sudo -e echo`, `env -S 'sh -c id' echo`, `sudo -h host echo x` and `nice 5 echo x`.
- An `AllowRule::bash_command("echo")` now allows `timeout 5s echo x` and `sudo --user root echo x`. The only program of these commands is `echo`. It still allows `sudo -u root echo x` and `timeout 5 echo x`.
- After an unknown wrapper option, a deny rule can match without need. For example, a rule for `rm` matches `sudo -h host rm x`.
- `resolve_all` and `command_names` can now give more than one entry for one segment, one for each possible program. For example, `sudo -h host rm x` gives `sudo`, `host` and `rm`.
- An entry of `resolve_all` can have no arguments and no redirects, also when the command has them. Only some entries have them. There are two groups of entries: the entries whose program is a full word, and the entries whose program is a part of a word, as in a split `-S` value. In each group, the first `rm`, the first `tee` and the first `dd` have them. The entry that `resolve_command` gives and the last entry have them too. Each other shell entry has, at most, its first `-c` word and the value of it.
- After `--`, a wrapper reads no more options. So `resolve_all` gives the program `-C` for `env -- -C / echo`, and an `AllowRule::bash_command("echo")` does not allow it.
- `resolve_command` gives the main reading. This reading reads each unknown wrapper option as a flag. For an unknown option, this is the result of the earlier release. There are exceptions. The earlier release read these options with a value: `sudo -h`, and `doas -c`, `-g`, `-h`, `-p`, `-r`, `-R`, `-t` and `-U`. They are unknown now, so the main reading reads them as a flag. For example, `resolve_command("sudo -h host rm x")` now gives `host`, and the earlier release gave `rm`. `resolve_all` gives both.
- An `AllowRule::bash_command("echo")` no longer allows `sudo -s echo`, `sudo -i echo`, `sudo --shell echo`, `sudo --login echo`, `sudo -su root echo` and `doas -s echo`. With `-s` or `-i`, sudo (or doas) runs a shell, and the shell runs the command. Deny rules and the guard still match `echo` in these lines.
- `resolve_all` now also gives the program `sudo` (or `doas`) for these lines. `resolve_command` does not change. `command_names` now gives `sudo` two times for them, as it does for `sudo -e`.
- `ParallelAgent` now keeps the tool round of each branch together. One branch
  at a time holds the floor, from the first event of a model response to the
  last result of its tool calls. The events of the other branches wait,
  token deltas included. The live output of a branch can wait while another
  branch holds the floor.
- `state[key]` and `OnSubagentStop` of a waiting branch can come before its
  events reach the consumer. `RunResult.last_call_usage` follows the order of
  the yielded events.
- A branch that ends with an open tool call now yields a synthetic
  `ToolOutputItem` with the cancel text in the live stream. This also occurs
  with no cancel, for example after an `OnHandoff` deny. Before, the text was
  only in the stored log.
- On a cancel, `ParallelAgent` now flushes the queued events of the other
  branches and closes each open round. A cancel can skip `OnSubagentStop`.
  The hook that a cancel interrupts is not called again. Hooks that had not
  started fire after the flush, best-effort.
- A host must not make tool progress wait on a stream event of a sibling
  branch. All branches run in the one task that polls the stream.
- A waiting branch keeps running. Its tools and handoffs can run before its
  events reach the consumer. A cancel when such an event arrives does not
  stop the tools of that branch. Before, the consumer saw each event before
  the agent polled that branch again. To stop a tool call, use a `PreToolUse`
  hook or a permission rule, not the event stream.
- The queue has no size limit. All events of a waiting branch stay in memory,
  token deltas included.
- After 64 queued events in a row with no output, `ParallelAgent` gives
  control back to the executor once and checks the cancel token. A branch
  that is always ready can no longer hold the task and hide a cancel. On a
  cancel, the flush takes at most 4096 more events from the branch streams.
- Sessions that were stored before this change keep their old shape.
- `GraphAgent` now keeps the tool round of each node together. One node at a
  time holds the floor, from the first event of a model response to the last
  result of its tool calls. The events of the other nodes wait, token deltas
  included. The live output of a node can wait while another node holds the
  floor.
- The `AgentUpdated` event of a node can also wait. The node then starts before
  the consumer sees the event, so a cancel on it does not always stop the node.
- A waiting node keeps running. Its tools can run, and even finish, before the
  consumer sees its `ToolCallItem`. Before, a consumer could cancel on
  `ToolCallItem` and stop the tool. To stop a tool call, use a `PreToolUse` hook
  or a permission rule, not the event stream.
- `state[<node name>]`, `OnSubagentStop` and the start of a successor can come
  before the consumer sees the events of the node.
  `RunResult.last_call_usage` follows the order of the yielded events.
- A node that ends with an open tool call now yields a synthetic
  `ToolOutputItem` with the cancel text in the live stream. This also occurs
  with no cancel, for example after an `OnHandoff` deny.
- After a cancel, `GraphAgent` no longer waits for nodes that are not ready. It
  takes the events that are ready at once, flushes and ends. Before, it could
  wait until a node ended. So a node that ends a moment after the cancel no
  longer gives the graph a terminal event. A direct `run` caller, a workflow
  parent and `AgentAsTool` can see this.
- If a cancel comes and the `run` call of a node is not ready, the agent now
  drops the call. Before, the agent waited for it. The stream can still hold
  the `AgentUpdated` of that node.
- After a cancel, `GraphAgent` yields no `TokenDelta`, `ReasoningDelta` or
  `ToolCallDelta`. A direct `run` caller sees this also for the node that holds
  the floor. A finished message holds the same text. The text of a response that
  did not finish is lost.
- `TokioRunner` takes at most 4096 events of a flush. A larger flush loses the
  rest.
- A cancel can skip `OnSubagentStop`. The hook that a cancel interrupts is not
  called again. Hooks that had not started fire after the flush, best-effort.
  These hooks do not race the cancel token. A hook that never returns can hold
  a direct caller of `run`.
- Under `TokioRunner`, a cancel or a timeout can come after the last node of a
  graph gave `RunCompleted`, while that node still waits, for example in
  `OnRunComplete`. If no node failed, the run now ends `Completed`. Before, it
  gave `RunError::Cancelled` or the timeout error.
- The cancel flush of `GraphAgent` and `ParallelAgent` polls each node or branch
  at least once, also one that has no wake yet. So after a cancel from another
  thread, the finished events of a nested agent are in the stream.
- A graph in a `ParallelAgent` branch can hold the outer floor for longer. It
  swallows the `RunCompleted` of a node that ends with text only. The outer
  floor then stays held until the graph yields its next event.
- The queue has no size limit. A waiting node and all its descendants can do
  their full run in the queue.
- A host must not make tool progress wait on a stream event of a sibling node.
  All nodes run in the one task that polls the stream.
- The guard and a deny rule now find the program after a wrapper or a nested `-S` in an `env -S` value. For example, they now find `rm` in `env -S 'sudo rm -rf /'`.
- `resolve_all` and `command_names` give more entries for such a line. For example, `env -S 'sudo rm x'` gives the programs `env`, `sudo` and `rm`.
- In `env -S 'sudo git push --force'`, the last entry of `resolve_all` is `git` with its arguments. The `sudo` entry has none.
- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.9.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.7...paigasus-helikon-core-v0.9.8) - 2026-12-19

### Fixed

- *(core)* SMA-970 read clobber redirects and continued lines in the command guard ([#505](https://github.com/SMK1085/paigasus-helikon/pull/505))
- *(providers-openai)* SMA-968 send assistant text to responses as a string ([#503](https://github.com/SMK1085/paigasus-helikon/pull/503))
- *(core)* SMA-969 apply the Bash allow and deny rules to wrappers ([#504](https://github.com/SMK1085/paigasus-helikon/pull/504))
- *(core)* SMA-966 check a redirect that has no command word ([#502](https://github.com/SMK1085/paigasus-helikon/pull/502))
- *(core)* SMA-965 end a command argument at the closer of its substitution ([#499](https://github.com/SMK1085/paigasus-helikon/pull/499))
- *(core)* SMA-956 end the finalizing turn with a user message ([#501](https://github.com/SMK1085/paigasus-helikon/pull/501))
- *(core)* SMA-964 end a redirect target at the closer of its substitution ([#498](https://github.com/SMK1085/paigasus-helikon/pull/498))

### Upgrade notes

- After a text answer, the finalizing request of an agent with an output type now ends with a user message. The message asks for the final answer as JSON. It gives the name of the schema. The text is: ``Give your final answer as a JSON value that matches the `{name}` schema. Reply with ONLY the JSON value — no prose, no code fences.`` Before, the request ended with the assistant answer. The transition returns the message in `conversation_appends`.
- Every provider gets the extra user message. The OpenAI Responses backend needs the `paigasus-helikon-providers-openai` release that contains SMA-968. An older release fails on this turn, because it rejects a history that holds an assistant text. The `Start` to `Finalizing` request, the repair request and the provider code do not change. On Gemini, this request no longer needs the "Continue." turn that the translator adds after a model turn.
- Some models rejected the old request, because it ended with an assistant message. These models now work: Claude Sonnet 4.6 (Anthropic API), Sonnet 5.5 and Opus 5.5 (Anthropic API and Bedrock), and Devstral 2 (Bedrock).
- With extended thinking on, the providers can now send the reasoning blocks of the text answer on the finalizing turn. Before, they did not send them, because the answer was the last message. The Anthropic provider still drops a block that has no valid signature. With `Adaptive`, the API can drop these blocks, because this turn has no agent tools.
- On Anthropic, a cache marker on the last message is now on the finalizing message, which the session does not store. A later run of the same session cannot read that cache entry.
- A custom driver must apply `conversation_appends`. The contract of `TransitionOutcome` already says this. A driver that ignores it sends a repair request with two assistant messages in a row.
- The change does not break replay on Temporal. The number and the order of the activities stay the same.
- `Runner::resume` after a failed finalizing call still ends with an assistant message. The finalizing message is not stored in the session. Start a run with a new user message instead.
- A segment with only a wrapper, such as `sudo -s` or `env`, now has the last wrapper as its program. `resolve_command` and `resolve_all` return it. Before, they dropped the segment.
- A `DenyRule::bash_command` also matches each wrapper that the parser removes. `DenyRule::bash_command("env")` now blocks `env FOO=1 make`. `DenyRule::bash_command("sudo")` now blocks `sudo -s`.
- An `AllowRule::bash_command("echo")` no longer allows `echo a; env`, because `env` is now a program. An `AllowRule::bash_command` for a wrapper name matches nothing.
- The write guard now matches a redirect without a command, such as `>/etc/passwd`, `sudo >/etc/passwd` and `env >.env`. Without an `ApprovalHandler`, the result is a deny.
- A host with its own deny check can call the new public function `command_match::command_names`. It returns the removed wrappers and the programs of each sub-command.

## [0.9.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.6...paigasus-helikon-core-v0.9.7) - 2026-12-18

### Other

- *(docs)* SMA-545 sweep the mdbook and add a drift check ([#490](https://github.com/SMK1085/paigasus-helikon/pull/490))

## [0.9.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.5...paigasus-helikon-core-v0.9.6) - 2026-12-16

### Fixed

- *(core)* SMA-874 give each tool call its own cancel token ([#480](https://github.com/SMK1085/paigasus-helikon/pull/480))

### Upgrade notes

- Each tool call now has its own cancel token. This token is a child of the run token. The call gets it in `ToolContext`. A tool's `cancel()` cancels only its own call and the tokens made from it, for example the run of an `AgentAsTool` sub-agent. Before, the cancel reached every call of the same batch.
- The same applies to hooks, models and custom agents inside an `AgentAsTool` sub-run. It also applies to the `OnSubagentStop` hooks of the parent. These hooks get a context with the call token.
- The visible effects: a sibling MCP call no longer stops, a sibling bash process is no longer killed, and a sibling `AgentAsTool` call no longer fails.
- A run cancel still reaches every call. If your code depended on one tool's cancel stopping its sibling calls, cancel the run token instead.
- The documented contract of `ToolContext::cancel` does not change. The Temporal runtime already used one context for each call, so it does not change.

## [0.9.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.4...paigasus-helikon-core-v0.9.5) - 2026-12-13

### Fixed

- *(providers)* SMA-914 map account-limit errors to quota exceeded and stop retrying them ([#465](https://github.com/SMK1085/paigasus-helikon/pull/465))
- *(core)* SMA-909 offer handoffs on the first turn of an agent with an output type and no tools ([#459](https://github.com/SMK1085/paigasus-helikon/pull/459))
- *(core)* SMA-908 fail a run after three turns with only unknown tool calls ([#460](https://github.com/SMK1085/paigasus-helikon/pull/460))

### Upgrade notes

- A new variant, `AgentError::UnknownToolCallsRepeated { turns, tool_names }`, fails the run when the model calls only unknown tools on 3 turns in sequence. The tool calls of the last turn do not run. The text is: `the model called only unknown tools on {turns} turns in sequence, so the run stopped and the last tool calls were not run: <names>`. Before, the run sent `unknown tool: <name>` to the model on each turn and continued until `max_turns`. The new variant is additive. The limit of 3 is fixed. You cannot configure it.
- A turn counts when the model makes at least one tool call and every tool call is unknown. An earlier turn counts only when its recorded tool result is `unknown tool: <name>`. The loop judges the current turn against the registered tools and handoffs.
- These events reset the count: new input (a `UserMessage` or a `System` item), a handoff, a turn-checkpoint `Inject` (local driver only), and a turn with at least one known tool call. A continuation with no new input continues the count of the earlier run. A text answer in the history does not reset the count for a run with no new input, for example `Runner::resume`.
- These agents now fail earlier: any agent with tools or handoffs, an agent with handoffs only, an `AgentAsTool` sub-agent (the parent sees a tool error), a workflow child and a `SwarmAgent` member.
- A streaming client can already have received `ToolCallDelta` events for the third turn before `RunFailed`. On AG-UI, the client sees `TOOL_CALL_START`, `TOOL_CALL_ARGS` and `TOOL_CALL_END`, then `RUN_ERROR`.
- A custom driver must append the items of the current turn to the conversation before it calls `transition()`. This is already the contract. The driver must also keep the `ToolResult` items with the text that the executor made. If it does not, the count is wrong and the rule does not fire.
- The change is replay-breaking for a Temporal run in progress. It affects a run whose model already made only unknown calls on 3 turns in sequence, and that already scheduled the tool activities of the third turn. On replay, `transition()` now fails the run at that turn. Temporal then reports a non-determinism error. Other runs replay without a change. Before the upgrade, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the `paigasus-helikon-runtime-temporal` crate docs.
- The set of registered tool names, MCP tool names included, is part of the replay surface. Drain the in-flight runs, or use a blue-green task queue, before you rename or remove a tool.
- On Temporal, `AgentError::UnknownToolCallsRepeated` arrives as `AgentError::Other` with the same text.
- An agent with an output type, handoffs and no tools now gets a normal first turn with its transfer tools. Before, it went directly to the finalizing turn and could never hand off.
- This corrects the 0.9.4 note "An agent with an output type and no tools does not change. It starts with the finalizing turn." That note is true only for an agent with no handoffs.
- Such an agent now makes two model calls when it does not hand off and its first turn gives text. The finalizing turn moves from turn 0 to turn 1. A call to an unknown tool on the first turn adds one more turn before the finalizing turn, if `max_turns` permits it. A repair turn also adds one more call.
- The run has one more `MessageOutput`, one more `ModelUsage`, one more `agent.turn` span and one more `gen_ai.chat` span. `OnTurnStart` fires at least two times. A hook that acts on turn 1 can now run on the finalizing turn.
- With `max_turns = 1`, the run still succeeds with two calls. With `max_turns = 1`, a call to an unknown tool on turn 0 now fails with `MaxTurnsExceeded`. Before, it went to the repair turn.
- A caller `ToolChoice` now reaches the first turn. With `ToolChoice::Required`, or a `ToolChoice::Tool { name }` that names a transfer tool, the model makes a transfer call when the provider sends the choice. An `OnHandoff` hook can still deny that handoff. Then the run fails with `AgentError::HookDenied`, and the target does not start. Bedrock omits a forced choice when extended thinking is on or the model rejects it. Then the model can answer with text and not hand off. A `ToolChoice::Tool { name }` that names a different tool now fails the first request on Bedrock and Gemini. The first turn does not declare that tool. Before, the finalizing turn cleared the choice, and the run completed. With `ToolChoice::None`, the first turn is an extra call with no handoff.
- After a handoff, the answer of the target is the final output. The output type of the parent does not apply. `collect_typed::<T>()` fails if the answer of the target does not deserialize into `T`. This happens, for example, when the target has no output type or an incompatible one.
- These agents change too, when they have an output type, handoffs and no tools: `SwarmAgent` members, `AgentAsTool` sub-agents, workflow children and graph nodes. A `SwarmAgent` with two or more members gives each member handoffs to the other members. So its members with an output type and no tools change. These members can now hand off, so another member can give the answer.
- The change is not replay-breaking on `paigasus-helikon-runtime-temporal`, because that runtime refuses handoffs.
- A custom durable driver that passes handoffs to `TransitionCtx` gets a different `Start` result for a run in progress. Let such runs finish on the old version before the upgrade.

### Added

- SMA-914 add `ModelError::QuotaExceeded { message }` for an account-limit error: no credit, a billing problem, or a spend or budget cap. `RetryingModel` does not retry it. A quota that resets on a time window stays `RateLimited`. A Temporal caller gets this error as `AgentError::Other` text.

## [0.9.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.3...paigasus-helikon-core-v0.9.4) - 2026-12-08

### Fixed

- *(core)* SMA-903 fail a no-tools run on a tool call and skip checks for unknown tools ([#458](https://github.com/SMK1085/paigasus-helikon/pull/458))

### Upgrade notes

- A new variant, `AgentError::ToolCallsWithoutTools { tool_names }`, fails the run when an agent has no tools and no handoffs, but the model called tools. The tool calls do not run. The text is: `the agent has no tools and no handoffs, but the model called tools, so the tool calls were not run: <names>`. Before, the run sent `unknown tool` to the model and continued. The new variant is additive.
- These agents now fail in this way:
  - an agent with no tools and no handoffs
  - an `AgentAsTool` sub-agent (the parent sees a tool error)
  - a workflow child
  - a single-member `SwarmAgent`
  - an agent whose `ToolSource`s resolve to zero tools

  An agent with an output type and no tools does not change. It starts with the finalizing turn.
- A `Length`, `ContentFilter` or `MalformedOutput` turn keeps `AgentError::ToolCallsNotRun` or `AgentError::MalformedModelTurn`. An agent with `ToolChoice::None` keeps `AgentError::ToolCallsForbidden`. An agent with tools still gets `unknown tool: <name>` for an unknown name, and the run continues.
- For a call to an unknown tool, there is now no `PreToolUse` hook, no permission check, no approval prompt and no `PermissionDenied` event. A `PreToolUse` deny reason does not reach the model for an unknown name. The model gets `unknown tool: <name>` at once. Before, a deny rule or a permission policy could give `permission denied: ...` for an unknown name.
- `execute_tool_call` no longer runs the authorize step for an unknown tool.
- A custom driver and a `DurableDriver` user must pass one tool set to `TransitionCtx` and to `AgentPlan::tool_defs`. This set must be the set that the driver executes. If the sets differ, `transition()` can fail a run that the driver could run.
- A streaming client can already have received `ToolCallDelta` events before `RunFailed`. On AG-UI, the client sees `TOOL_CALL_START`, `TOOL_CALL_ARGS` and `TOOL_CALL_END`, then `RUN_ERROR`.
- On Temporal, `AgentError::ToolCallsWithoutTools` arrives as `AgentError::Other` with the same text, as `AgentError::ToolCallsForbidden` does.
- The `transition()` change is replay-breaking for a Temporal run in progress. It affects a run whose agent has no tools and that already scheduled a tool activity for an unknown call. On replay, `transition()` now fails the run at that turn. Temporal then reports a non-determinism error. Before the upgrade, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the `paigasus-helikon-runtime-temporal` crate docs.
- The change to `execute_tool_call` is not replay-breaking. Temporal records the activity result, and a replay does not run the activity again.

## [0.9.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.2...paigasus-helikon-core-v0.9.3) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.9.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.1...paigasus-helikon-core-v0.9.2) - 2026-12-06

### Fixed

- *(core)* SMA-871 fail the run when the model calls a tool under tool_choice none ([#439](https://github.com/SMK1085/paigasus-helikon/pull/439))

### Upgrade notes

- This change is replay-breaking for a Temporal run that is in progress. It affects a run with a `ToolChoice::None` model turn that holds a tool call and that already scheduled the tool activity. On replay, `transition` now fails the run at that turn, so Temporal reports a non-determinism error. Bedrock runs are not affected, because Bedrock never gives such a turn to the loop.
- Before the upgrade, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the `paigasus-helikon-runtime-temporal` crate docs.
- An agent with `tool_choice` set to `Some(ToolChoice::None)` now fails the run with `AgentError::ToolCallsForbidden` when a model turn holds a tool call or a handoff call. Before, the tool ran, or for an unknown tool name, the model received the result `unknown tool` and the run continued. No new tool call runs now. A resume still runs the approved calls that a run deferred before the upgrade. A `Length`, `ContentFilter` or `MalformedOutput` turn keeps `AgentError::ToolCallsNotRun`. A finalizing turn for an output type does not change: a tool call on that turn does not run. If the driver can reassemble the tool call, the loop sends one repair turn. A repair turn that reaches validation and is invalid gives `AgentError::InvalidStructuredOutput`. Sometimes the driver cannot reassemble a tool call on either turn. Then the run fails with `AgentError::ToolCallsNotRun` or `AgentError::Other`, and the loop sends no repair turn.
- Bedrock refuses the call in its stream. The run fails with `AgentError::Model(ModelError::Other(..))`. On Temporal, the Bedrock refusal is a failed `call_model` activity, and the run fails with `AgentError::Other`.
- On Temporal, `AgentError::ToolCallsForbidden` arrives as `AgentError::Other` with the same text.
- A streaming client can already have received the tool call deltas before `RunFailed`.
- With `tool_choice` unset or set to another value, nothing changes.

## [0.9.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.9.0...paigasus-helikon-core-v0.9.1) - 2026-12-04

### Fixed

- *(providers)* SMA-878 report tool_calls when bedrock ends a tool call with end_turn ([#420](https://github.com/SMK1085/paigasus-helikon/pull/420))

## [0.9.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.9...paigasus-helikon-core-v0.9.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Breaking release, 0.9.0.

- `ModelSettings` has a new field `cache: Option<CacheHint>`. Add `cache: None` to each struct literal, or use `..Default::default()`.
- `TokenUsage` has a new field `cache_creation_input_tokens`. Add `cache_creation_input_tokens: 0` to each construction.
- `RunResult` has a new field `last_call_usage: Option<TokenUsage>`. Add `..` to each exhaustive pattern. For workflow agents (Sequential, Parallel, Loop), `last_call_usage` is the usage of the model call that finished last. For a `ParallelAgent` that is the call that finished last in any branch.
- `ModelEvent::Usage` has a new field `cache_creation_input_tokens: Option<u32>`. Add `cache_creation_input_tokens: None` to each construction. Add `..` to each pattern.
- `AgentEvent` has a new variant `ModelUsage`. The runner emits it once per model response. It comes after the raw deltas of that response and before its semantic items (`MessageOutput`, `ToolCallItem`, ...) and its terminal event. Add an arm or a wildcard to each exhaustive `match`. The AG-UI mapping gives no frame for it. The axum and actix SSE streams and `RunResponse.events` carry it.
- `input_tokens` now counts every prompt token, cached tokens included. `cached_input_tokens` and `cache_creation_input_tokens` are parts of `input_tokens`.

## [0.8.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.8...paigasus-helikon-core-v0.8.9) - 2026-11-29

### Other

- *(providers)* SMA-873 record the live probes of the malformed-output stop reasons ([#414](https://github.com/SMK1085/paigasus-helikon/pull/414))

## [0.8.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.7...paigasus-helikon-core-v0.8.8) - 2026-11-29

### Fixed

- *(core)* SMA-872 stop tool calls and workflow children after a cancel ([#412](https://github.com/SMK1085/paigasus-helikon/pull/412))

## [0.8.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.6...paigasus-helikon-core-v0.8.7) - 2026-11-28

### Added

- *(core)* SMA-870 add `FinishReason::MalformedOutput(String)`. A provider sets it when it reports that the model produced malformed output, for example a bad tool call. The string is the raw provider stop value, for example `"malformed_tool_use"` or `"MALFORMED_FUNCTION_CALL"`.
- *(core)* SMA-870 add `AgentError::MalformedModelTurn { finish_reason }`. The loop returns it for a `MalformedOutput` turn that holds no complete tool call.

### Fixed

- *(core)* SMA-870 fail a model turn that ends with `FinishReason::MalformedOutput`. The loop does not run the tool calls of that turn and does not accept the turn as a final answer. A turn with tool calls fails with `AgentError::ToolCallsNotRun`. A turn with no tool call fails with `AgentError::MalformedModelTurn`. The loop emits `MessageOutput` for each assistant message of the turn before `RunFailed`.
- *(core)* SMA-870 on the structured-output finalizing turn, a `MalformedOutput` turn fails validation, so the loop sends the repair turn. If the repair turn also ends with `MalformedOutput`, the run fails with `AgentError::InvalidStructuredOutput`. A turn with a tool call whose arguments do not parse gets no repair: it fails with `AgentError::ToolCallsNotRun`.
- *(core)* SMA-870 the local driver reports `AgentError::ToolCallsNotRun` for a `MalformedOutput` turn whose tool call arguments are not complete JSON. Before, it reported `AgentError::Other`.

### Upgrade notes

- After the upgrade, a run that gets a malformed stop fails at that turn. On the structured-output finalizing turn, the loop repairs the turn instead, if its tool-call arguments parse. Before, the loop ran the tool calls, or the run ended as a success.
- To detect a malformed failure, match `AgentError::MalformedModelTurn` and also `AgentError::ToolCallsNotRun { finish_reason: Some(FinishReason::MalformedOutput(_)), .. }`. On the structured-output finalizing and repair turns, a malformed failure arrives as `AgentError::InvalidStructuredOutput`. On the Temporal runtime, both errors arrive as `AgentError::Other` with the same text. A turn with broken tool call arguments fails inside the `call_model` activity.
- This release changes `transition`, but replay of an old Temporal history is safe. An old history holds the raw value as `FinishReason::Other(..)`, for example `Other("malformed_tool_use")`. A new worker replays that value with the `Other` rule, so the commands do not change.
- An old workflow worker cannot decode a new `call_model` result that holds `MalformedOutput`. The run then completes as failed with a message that starts with `Payload conversion failed`. It does not retry and does not wait for a new worker. This occurs only when `call_model` ran on a new worker, got a malformed stop, and the next workflow task ran on an old worker.
- An old activity worker still sends `Other(..)` for a malformed stop. Until you upgrade every activity worker, a new workflow worker runs those turns with the old rule.
- On Temporal, if the tool call arguments of a malformed turn are not complete JSON, the `call_model` activity fails with the reassembly text. The local driver gives the `ToolCallsNotRun` text.
- Upgrade every worker before new runs start. During a rolling upgrade, a malformed stop can end a run with a `Payload conversion failed` error. To prevent this, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the `paigasus-helikon-runtime-temporal` crate docs.

## [0.8.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.5...paigasus-helikon-core-v0.8.6) - 2026-11-28

### Fixed

- *(core)* SMA-869 end a cancelled run as cancelled, not completed ([#408](https://github.com/SMK1085/paigasus-helikon/pull/408))

## [0.8.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.4...paigasus-helikon-core-v0.8.5) - 2026-11-28

### Fixed

- *(core)* SMA-864 do not run tool calls from a cut or filtered model turn ([#406](https://github.com/SMK1085/paigasus-helikon/pull/406))

### Upgrade notes

- This change is replay-breaking for a Temporal run that is in progress. It affects a run with a `Length` or `ContentFilter` model turn that holds tool calls. On replay, `transition` now fails the run at that turn, so Temporal reports a non-determinism error.
- Before the upgrade, drain the in-flight runs, or use a blue-green task queue. See "Upgrade Discipline and Determinism" in the `paigasus-helikon-runtime-temporal` crate docs.
- A `Length` or `ContentFilter` turn with tool calls now fails the run with `AgentError::ToolCallsNotRun`. Before, the loop ran the tool calls. On Temporal, the error arrives as `AgentError::Other` with the same text, if the tool call arguments parse. If the tool call arguments are not complete JSON, or the stream has no `Finish`, the `call_model` activity fails with the reassembly text.
- A model stream that ends with no `Finish` event and holds tool calls now fails with `AgentError::ToolCallsNotRun { finish_reason: None, .. }`. A custom `Model` must emit `Finish`. An OpenAI-compatible server that sends no `finish_reason` is one example of such a stream.
- A cancelled run can end its stream with no terminal event. `AgentAsTool` now returns a `ToolError` for a cancelled sub-agent, not an empty string.

## [0.8.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.3...paigasus-helikon-core-v0.8.4) - 2026-11-27

### Added

- *(core)* SMA-868 add `ModelError::Rejected { status, error_type, message }` for a non-retryable http 4xx. `RetryingModel` does not retry it.

## [0.8.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.2...paigasus-helikon-core-v0.8.3) - 2026-11-22

### Fixed

- *(providers)* SMA-854 send each anthropic text block at its own position ([#393](https://github.com/SMK1085/paigasus-helikon/pull/393))

## [0.8.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.1...paigasus-helikon-core-v0.8.2) - 2026-11-22

### Other

- *(providers)* SMA-567 extend the stream conformance suite to reasoning, parallel and zero-argument tool calls ([#392](https://github.com/SMK1085/paigasus-helikon/pull/392))

## [0.8.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.8.0...paigasus-helikon-core-v0.8.1) - 2026-11-21

### Fixed

- *(core)* SMA-621 refuse a turn with parallel blank call_id tool calls ([#378](https://github.com/SMK1085/paigasus-helikon/pull/378))

## [0.8.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.7.0...paigasus-helikon-core-v0.8.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Fixed

- *(providers)* SMA-827 round trip gemini thought signatures through a provider data part ([#373](https://github.com/SMK1085/paigasus-helikon/pull/373))

### Upgrade notes

- Build a `ToolDef` with `ToolDef::new` or `ToolDef::from_tool`. A struct literal and exhaustive destructuring no longer compile, because `ToolDef` is now `#[non_exhaustive]`.
- Upgrade `paigasus-helikon-core`, `paigasus-helikon` and the direct sibling dependencies together. Run `cargo tree -d` to check that the build has one copy of core.
- A tool wrapper must forward `Tool::provider_types`.
- The JSON of a `ToolDef` with no provider types does not change.

## [0.7.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.6.0...paigasus-helikon-core-v0.7.0) - 2026-11-20

### Fixed

- *(core)* SMA-810 give each handoff transfer call a tool result ([#358](https://github.com/SMK1085/paigasus-helikon/pull/358))

### Other

- *(deps)* [**breaking**] SMA-831 upgrade jiff to 1 ([#367](https://github.com/SMK1085/paigasus-helikon/pull/367))
- *(core)* SMA-828 share the deferral test helpers with runtime-tokio ([#366](https://github.com/SMK1085/paigasus-helikon/pull/366))
- *(core)* SMA-826 move the shared core test helpers into tests/common ([#359](https://github.com/SMK1085/paigasus-helikon/pull/359))

### Upgrade notes

- This release requires `jiff` 1. The `ts` fields of `SessionEvent` and the return value of `SessionEvent::ts()` now have the type `jiff::Timestamp` from jiff 1. A `Timestamp` from jiff 0.2 is a different type.
- If your code passes a `Timestamp` into a `SessionEvent`, or uses the value from `ts()` with jiff code, change your `jiff` requirement to `1`. Read the [jiff 1.0 changelog](https://github.com/BurntSushi/jiff/blob/master/CHANGELOG.md) for the APIs that jiff renamed.
- If your code uses only the constructors that set `ts` to the current time (for example `SessionEvent::user_message`) and does not read `ts`, it needs no change.
- Upgrade `paigasus-helikon-core` and `paigasus-helikon` to 0.7 together.
- The next patch release of each other `paigasus-helikon-*` crate requires core 0.7. If your `Cargo.toml` requires `paigasus-helikon-core` 0.6 directly, change it to `0.7` before you run `cargo update`. If you cannot upgrade core yet, keep the other `paigasus-helikon-*` crates at their current versions with `cargo update --precise`. Two copies of core in one build cause errors such as "trait not implemented". Run `cargo tree -d` to find the copies.
- The JSON format of a stored `SessionEvent` does not change. Session rows that an earlier version wrote stay readable.

## [0.6.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.21...paigasus-helikon-core-v0.6.0) - 2026-11-20

### Added

- *(core)* SMA-804 add a turn-boundary checkpoint to runcontext ([#346](https://github.com/SMK1085/paigasus-helikon/pull/346))
- *(core)* SMA-803 add deferred tool calls ([#344](https://github.com/SMK1085/paigasus-helikon/pull/344))

### Upgrade notes

- Once a host stores a `tool_deferred` event, it cannot roll back below this version, because an older reader cannot parse the row. Enable deferral only after every reader of the session store runs this version.

## [0.5.21](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.20...paigasus-helikon-core-v0.5.21) - 2026-11-12

### Other

- *(deps)* SMA-763 ignore rustsec-2026-0459 until sqlx allows libsqlite3-sys 0.39 ([#334](https://github.com/SMK1085/paigasus-helikon/pull/334))

## [0.5.20](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.19...paigasus-helikon-core-v0.5.20) - 2026-09-06

### Fixed

- *(providers)* SMA-616 stop litellm dropping a blank-id call's name ([#243](https://github.com/SMK1085/paigasus-helikon/pull/243))

## [0.5.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.18...paigasus-helikon-core-v0.5.19) - 2026-08-22

### Added

- *(core)* SMA-568 adopt paigasus:: tracing targets in core and the runtimes ([#216](https://github.com/SMK1085/paigasus-helikon/pull/216))

## [0.5.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.17...paigasus-helikon-core-v0.5.18) - 2026-08-22

### Fixed

- *(providers)* SMA-533 add a cross-provider stream conformance suite and fix the responses finish reason ([#211](https://github.com/SMK1085/paigasus-helikon/pull/211))

## [0.5.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.16...paigasus-helikon-core-v0.5.17) - 2026-08-16

### Added

- *(core)* SMA-515 add terminal_event and From<RunInterrupt> for RunError ([#195](https://github.com/SMK1085/paigasus-helikon/pull/195))

## [0.5.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.15...paigasus-helikon-core-v0.5.16) - 2026-08-14

### Added

- *(core)* SMA-422 hoist the terminal-vs-cancel precedence resolver into core ([#193](https://github.com/SMK1085/paigasus-helikon/pull/193))

## [0.5.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.14...paigasus-helikon-core-v0.5.15) - 2026-07-18

### Fixed

- *(runtime-agentcore)* SMA-456 finalize one-shot json runs on client disconnect ([#150](https://github.com/SMK1085/paigasus-helikon/pull/150))

## [0.5.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.13...paigasus-helikon-core-v0.5.14) - 2026-07-07

### Added

- *(evals)* SMA-333 add evals crate, cli subcommands, and swarm/graph agents ([#138](https://github.com/SMK1085/paigasus-helikon/pull/138))

## [0.5.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.12...paigasus-helikon-core-v0.5.13) - 2026-07-06

### Added

- *(core)* SMA-332 derive `Serialize`/`Deserialize` on `ModelRequest`, `ToolDef`, `ModelSettings`, `FinishReason`, `ToolChoice`, `ResponseFormat`, `ToolCallRequest`, and `ToolCallOutcome`, for durable-runtime checkpointing
- *(core)* SMA-332 add `ModelTurnAccumulator` (with `ModelTurn::new`), hoisting the streaming model-turn accumulation logic out of `LlmAgent::run` so durable runners can drive it activity-by-activity
- *(core)* SMA-332 expose `execute_tool_call` / `RunContext::authorize_tool` as standalone entry points into the tool-call authorize-and-redact pipeline, previously private to `LlmAgent::run`
- *(core)* SMA-332 derive `Serialize`/`Deserialize` on `OutputType` (validator field skipped; deserializes to a fail-closed stand-in)

## [0.5.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.11...paigasus-helikon-core-v0.5.12) - 2026-06-29

### Added

- *(core)* SMA-330 add CompactingSession, token counting, and shared session conformance suite ([#124](https://github.com/SMK1085/paigasus-helikon/pull/124))

### Added

- *(core)* SMA-410 add `ToolSource` trait and `ToolSourceError`; `LlmAgentBuilder` gains `tool_source` / `tool_sources` / `shared_tool_source` / `shared_tool_sources` / `mcp_servers` and an async `build_resolved` finalizer

## [0.5.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.9...paigasus-helikon-core-v0.5.10) - 2026-06-21

### Other

- update Cargo.toml dependencies

## [0.5.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.8...paigasus-helikon-core-v0.5.9) - 2026-06-20

### Added

- *(core)* SMA-403 add runcontext ephemeral constructor and dependency setters ([#105](https://github.com/SMK1085/paigasus-helikon/pull/105))

## [0.5.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.7...paigasus-helikon-core-v0.5.8) - 2026-06-20

### Added

- *(core)* SMA-415 add DontAsk mode + filesystem path rules ([#103](https://github.com/SMK1085/paigasus-helikon/pull/103))

## [0.5.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.6...paigasus-helikon-core-v0.5.7) - 2026-06-18

### Added

- *(core)* SMA-414 add operator-aware deny matching, destructive breaker, and output redaction ([#101](https://github.com/SMK1085/paigasus-helikon/pull/101))

## [0.5.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.5...paigasus-helikon-core-v0.5.6) - 2026-06-17

### Added

- *(runtime-tokio)* SMA-393 add RetryingModel retry decorator for transient errors ([#97](https://github.com/SMK1085/paigasus-helikon/pull/97))

## [0.5.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.4...paigasus-helikon-core-v0.5.5) - 2026-06-16

### Other

- *(repo)* SMA-424 refresh crate READMEs to match the shipped surface ([#93](https://github.com/SMK1085/paigasus-helikon/pull/93))

## [0.5.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.3...paigasus-helikon-core-v0.5.4) - 2026-06-16

### Fixed

- *(runtime-tokio)* SMA-421 keep a genuine terminal over a late cancel/timeout ([#86](https://github.com/SMK1085/paigasus-helikon/pull/86))

## [0.5.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.2...paigasus-helikon-core-v0.5.3) - 2026-06-15

### Added

- *(runtime-tokio)* SMA-392 wire session persistence into the run lifecycle ([#84](https://github.com/SMK1085/paigasus-helikon/pull/84))

## [0.5.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.1...paigasus-helikon-core-v0.5.2) - 2026-06-14

### Added

- *(core)* SMA-418 add atomic increment_u64_if_below for exact max_uses cap ([#80](https://github.com/SMK1085/paigasus-helikon/pull/80))

## [0.5.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.5.0...paigasus-helikon-core-v0.5.1) - 2026-06-13

### Added

- *(core)* SMA-328 add `ToolError::Denied { reason }` variant for tool-intrinsic boundary violations.

## [0.5.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.4.1...paigasus-helikon-core-v0.5.0) - 2026-06-08

### Added

- *(core)* SMA-326 add guardrails, hooks & permission policy ([#71](https://github.com/SMK1085/paigasus-helikon/pull/71))

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.4.0...paigasus-helikon-core-v0.4.1) - 2026-06-04

### Added

- *(core)* SMA-325 add workflow agents (SequentialAgent, ParallelAgent, LoopAgent) ([#68](https://github.com/SMK1085/paigasus-helikon/pull/68))

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.3.0...paigasus-helikon-core-v0.4.0) - 2026-06-04

### Added

- *(core)* [**breaking**] SMA-324 add multi-agent handoff + AgentAsTool ([#61](https://github.com/SMK1085/paigasus-helikon/pull/61))

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.2.4...paigasus-helikon-core-v0.3.0) - 2026-06-01

### Fixed

- *(core)* [**breaking**] SMA-402 report cumulative token usage across all turns ([#53](https://github.com/SMK1085/paigasus-helikon/pull/53))

## [0.2.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.2.3...paigasus-helikon-core-v0.2.4) - 2026-05-31

### Added

- *(core)* SMA-322 emit opentelemetry genai-semconv spans ([#51](https://github.com/SMK1085/paigasus-helikon/pull/51))

## [0.2.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.2.2...paigasus-helikon-core-v0.2.3) - 2026-05-30

### Other

- *(core)* SMA-346 derive `Debug` on `FailureSlot` (public type) and drop a redundant `String` clone at the `build_items` failure site. Published alongside `paigasus-helikon-runtime-tokio` 0.1.1, which wires the runner boundary to this API.

## [0.2.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.2.1...paigasus-helikon-core-v0.2.2) - 2026-05-29

### Added

- *(core)* SMA-346 surface the structured `AgentError` at the runner boundary: add `FailureSlot`, `RunContext::failure_handle`, and `RunResultStreaming::with_failure`. `Runner::run` and `collect`/`collect_typed` now return `RunError::Agent(AgentError::…)` for agent failures instead of an opaque string; `AgentEvent::RunFailed { error: String }` is unchanged. Publishes the API that `paigasus-helikon-runtime-tokio` depends on in the same change.

## [0.2.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.2.0...paigasus-helikon-core-v0.2.1) - 2026-05-29

### Added

- *(core)* SMA-321 add `RunConfig::timeout` and `parallel_tool_call_limit` (+ builders), `RunError::Timeout`, `RunContext::{with_run_config, run_config}`, and bounded tool-call concurrency. Publishes the API that `paigasus-helikon-runtime-tokio` 0.1.0 depends on (the runtime crate's first publish failed against the stale core 0.2.0).

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.1.1...paigasus-helikon-core-v0.2.0) - 2026-05-29

### Added

- *(core)* [**breaking**] SMA-320 honor output_type<T> with structured validation and one-shot repair ([#43](https://github.com/SMK1085/paigasus-helikon/pull/43))

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-core-v0.1.0...paigasus-helikon-core-v0.1.1) - 2026-05-28

### Other

- *(core)* SMA-386 re-bless trybuild stderr for rustc 1.96.0 ([#41](https://github.com/SMK1085/paigasus-helikon/pull/41))

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-core-v0.1.0) - 2026-05-22

### Added

- *(core)* SMA-314 add LlmAgent + explicit LoopState state machine ([#20](https://github.com/SMK1085/paigasus-helikon/pull/20))
- *(core)* SMA-313 concrete shared types (Item, AgentEvent, RunContext, RunResult, ToolContext) ([#18](https://github.com/SMK1085/paigasus-helikon/pull/18))
- *(core)* SMA-312 define core trait surface ([#17](https://github.com/SMK1085/paigasus-helikon/pull/17))
- *(core)* SMA-307 add release-plz smoketest docstring ([#7](https://github.com/SMK1085/paigasus-helikon/pull/7))
- *(core)* SMA-304 add paigasus-helikon-core stub crate

### Other

- *(release)* SMA-347 escape release-plz 0.0.0 trap for core and facade ([#22](https://github.com/SMK1085/paigasus-helikon/pull/22))
- release v0.0.0 ([#6](https://github.com/SMK1085/paigasus-helikon/pull/6))
- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-core-v0.0.0) - 2026-05-17

### Added

- *(core)* SMA-304 add paigasus-helikon-core stub crate

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
