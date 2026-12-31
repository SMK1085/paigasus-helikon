# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.6.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.9...paigasus-helikon-tools-v0.6.10) - 2026-12-31

### Other

- *(tools)* SMA-1147 fork the limited child of the cannot_start test ([#572](https://github.com/SMK1085/paigasus-helikon/pull/572))

## [0.6.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.8...paigasus-helikon-tools-v0.6.9) - 2026-12-29

### Fixed

- *(core)* SMA-1035 read the commands of a substitution at each position ([#549](https://github.com/SMK1085/paigasus-helikon/pull/549))

### Fixed

- The `BashTool` deny list now reads the commands of `$(…)`, backticks, `<(…)` and `>(…)` at each position. So a deny entry for `rm` refuses `echo "$(rm x)"` and `X=$(rm x)`.

### Upgrade notes

- A deny list now refuses more lines, such as `X=$(git rev-parse HEAD)` with a deny list of `git`.
- The allow list permits and refuses the same lines as before. The reason of a refused line can change: for `echo $(touch c)` and the list `echo`, it names `touch` now.

## [0.6.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.7...paigasus-helikon-tools-v0.6.8) - 2026-12-26

### Fixed

- *(core)* SMA-1034 read the command after a shell keyword or an opener ([#541](https://github.com/SMK1085/paigasus-helikon/pull/541))

### Fixed

- The `BashTool` deny list now reads the command after a shell keyword, `!`, `{`, a `case` pattern and a function head, and after a `(`, `$(` or backtick at the start of a command. So a deny entry for `rm` refuses `if true; then rm -rf .; fi` and `(rm -rf .)`. The allow list is not changed.

### Upgrade notes

- A deny list now refuses more lines, such as `if true; then rm x; fi` with a deny list of `rm`. The allow list is not changed.

## [0.6.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.6...paigasus-helikon-tools-v0.6.7) - 2026-12-26

### Fixed

- *(core)* SMA-1031 read a word after an output copy also as the file, as zsh does ([#536](https://github.com/SMK1085/paigasus-helikon/pull/536))

### Fixed

- The `BashTool` deny list and allow list now also read the zsh meaning of `>&-word`, a write to the file `-word`, when another form that hides a command is on the line. So a deny list of `rm` blocks `<&1 >&-ls rm x`, and a list of `ls` no longer permits `>! ls >&-ls touch c`. An allow list needs `1`, `ls` and `touch` for `<&1 >&-ls touch c`. A deny list of `rm` blocks `<&1 >&-echo rm x`, although bash runs only `echo`.

## [0.6.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.5...paigasus-helikon-tools-v0.6.6) - 2026-12-25

### Fixed

- *(core)* SMA-1022 read the command behind redirects, assignments and substitutions in the guards and rules ([#532](https://github.com/SMK1085/paigasus-helikon/pull/532))

### Fixed

- A `BashTool` allow list now refuses some lines that hide another command behind a redirect. Before, each allow list permitted `>&-reboot`, a list of `git` permitted `git status; >&-bash<f`, and a list of `ls` permitted `>! ls bash x` (not on Windows).
- The `BashTool` deny list now reads the command after a redirect, an assignment or a substitution that hid it. So a deny list of `rm` blocks `<&1 rm x`, `>&-rm x`, `{fd}<f rm x`, `X=$(date +%s) rm x`, `env $(cat .env) rm x`, `env $VARS rm x` and `>! f rm x`.

### Upgrade notes

- An allow list needs each name that the matcher gives for a line. `<&0 ls` now needs `0` and `ls`, and `>! f ls` needs `f` and `ls`. Before, `0` or `f` was sufficient.
- A deny list can now block some lines without need. For example, a deny list of `rm` blocks `env $(which docker) rm x` and `env $DOCKER rm x`.

## [0.6.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.4...paigasus-helikon-tools-v0.6.5) - 2026-12-24

### Other

- updated the following local packages: paigasus-helikon-core

## [0.6.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.3...paigasus-helikon-tools-v0.6.4) - 2026-12-23

### Fixed

- *(workspace)* SMA-849 raise the msrv to 1.95 and verify it for the full workspace ([#527](https://github.com/SMK1085/paigasus-helikon/pull/527))
- *(core)* SMA-1005 close eight gaps in the command guards ([#522](https://github.com/SMK1085/paigasus-helikon/pull/522))
- *(core)* SMA-977 make a bash allow rule refuse a line it cannot read ([#518](https://github.com/SMK1085/paigasus-helikon/pull/518))
- *(core)* SMA-984 read a wrapper inside an env -S value ([#516](https://github.com/SMK1085/paigasus-helikon/pull/516))
- *(core)* SMA-985 give the sudo reading for sudo -s and sudo -i ([#515](https://github.com/SMK1085/paigasus-helikon/pull/515))
- *(core)* SMA-971 read wrapper option values in the bash rules and the command guard ([#511](https://github.com/SMK1085/paigasus-helikon/pull/511))

### Other

- *(core)* SMA-1024 keep two time-limited tests stable on a slow runner ([#526](https://github.com/SMK1085/paigasus-helikon/pull/526))

### Fixed

- A `BashTool` allow list now refuses a line that can run a command that the parser did not read. Examples are `echo $(env)`, `` echo `env` ``, `X=$(env)`, a here-document and `bash -c 'echo $(env)'`. Before, an allow list of `echo` permitted `echo $(env)`. The deny list does not change.
- A `BashTool` allow list also refuses a line with a shell when the outer shell can expand the payload, for example `X='$(env)'; bash -c "echo $X"`. It also refuses the zsh forms that evaluate a value as arithmetic, such as `$=a[x]`, `SECONDS=x` and `exit $x`, the zsh glob forms `$~x` and `zsh -o globsubst -c …`, and the words `alias`, `hash`, `repeat` and `setopt`.
- A `BashTool` allow list also refuses each line with a `zsh`, also `zsh -c 'echo x'`. zsh reads `$ZDOTDIR/.zshenv` (by default `$HOME/.zshenv`) before its payload, also when it is not interactive. An earlier command can write code into that file.
- A `BashTool` allow list now refuses a variable assignment that is not on a safe list, a program that runs a command from its arguments (such as `xargs` or `find -exec`), many `git` forms and an output redirect into `.git`.
- A `BashTool` allow list now refuses `sudo -s`, each other `sudo` without a readable command, `unset`, and a `/dev/tcp/` or `/dev/udp/` path.
- On Windows, a `BashTool` allow list now refuses a line that `cmd.exe` reads in another way than `sh`.
- The `BashTool` deny list now reads the commands after a comment that has a quote, the quotes and escapes in an `env -S` value, and forms such as `bash -lc 'x'` and `ksh -c 'x'`.

### Upgrade notes

- An agent without an approval handler that runs `sudo`, `doas`, `su`, `pkexec` or `run0` is now denied. The new default guard of `paigasus-helikon-core` does this. To turn it off and to keep the destructive guards, write `.without_default_guards().with_guard_rules(GuardRule::destructive_defaults())`.
- An allow list now refuses more lines, and no approval can change this. Examples are `echo x | xargs grep x`, `FOO=1 make`, `GIT_PAGER=cat git log` and `git config --get user.name`.
- On Windows, it also refuses `git diff HEAD^`, `git log --format=%h` and each line with a quote or a `\`.
- In `DontAsk` mode, a line that an allow list permitted before can now be denied. The reason says that the allow list cannot check the line.
- The refused lines include `echo ${HOME:-/tmp}`, `cat <<EOF`, `[ -f "$x" ]`, `env FOO=1 make`, `time make`, `bash script.sh`, `bash -c "echo $HOME"`, `x='a[1]'` and `COLUMNS=80`. The plain form still passes, for example `echo "$HOME"` (not on Windows) and `make`.
- The `BashTool` lists now read the options of each wrapper. They use the new readings of `paigasus-helikon-core`.
- An allow list `echo` now permits `timeout 5s echo x`. Before, it denied it.
- An allow list `echo` now denies `echo 'id' | sudo -sp echo`. Before, it permitted it.
- A deny list `rm` now blocks `timeout 5s rm -rf /` and `sudo --user root rm x`. Before, it did not block them.
- After an unknown wrapper option, the wrapper is also a possible program. Then the allow list must also have the wrapper. For example, `nice --x y rm` can need `nice` in the list. A line in which `sudo` or `doas` is a possible program, such as `sudo -h host rm x`, is refused.
- An allow list `echo` now denies `sudo -s echo` and `sudo -i echo`. Before, it permitted them.
- An entry `sudo` in the allow list does not permit these lines. A deny list entry `sudo` blocks the commands that start with `sudo`. Also add `doas`. The list does not match a name with a path, such as `/usr/bin/sudo`. The deny list and the guard still match `X` in `sudo -s X`.
- A deny list `rm` now blocks `env -S 'sudo rm x'`.
- An allow list `env`, `sudo` no longer permits `env -S 'sudo rm x'`, because `rm` is not in the list.
- The minimum supported Rust version is now 1.95. Before, it was 1.94.

## [0.6.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.2...paigasus-helikon-tools-v0.6.3) - 2026-12-21

### Fixed

- *(providers-openai)* SMA-962 move examples, docs and cli off the retired openai models ([#508](https://github.com/SMK1085/paigasus-helikon/pull/508))

## [0.6.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.1...paigasus-helikon-tools-v0.6.2) - 2026-12-19

### Fixed

- *(core)* SMA-970 read clobber redirects and continued lines in the command guard ([#505](https://github.com/SMK1085/paigasus-helikon/pull/505))
- *(core)* SMA-969 apply the Bash allow and deny rules to wrappers ([#504](https://github.com/SMK1085/paigasus-helikon/pull/504))
- *(core)* SMA-966 check a redirect that has no command word ([#502](https://github.com/SMK1085/paigasus-helikon/pull/502))

### Upgrade notes

- The `BashTool` deny list now matches a wrapper such as `sudo` or `env`. An entry `sudo` blocks `sudo rm x`.
- A wrapper alone, such as `env`, is now a program for the allow list. An allow list without `env` now denies `env | grep PATH`.

## [0.6.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.6.0...paigasus-helikon-tools-v0.6.1) - 2026-12-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.6.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.5.7...paigasus-helikon-tools-v0.6.0) - 2026-12-16

### Added

- *(tools)* [**breaking**] SMA-942 end the namespace sandbox exactly, limit open files and rate-limit relay warnings ([#482](https://github.com/SMK1085/paigasus-helikon/pull/482))

### Other

- *(tools)* SMA-952 make the exact-end test scan cheaply and use half the memory ([#489](https://github.com/SMK1085/paigasus-helikon/pull/489))

### Changed

- Breaking: the namespace mode gives each command at most 1024 open files by default (soft and hard). Use `NamespaceBuilder::max_open_files` to raise it.

## [0.5.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.5.6...paigasus-helikon-tools-v0.5.7) - 2026-12-14

### Added

- *(tools)* SMA-920 add a namespace mode to the linux os sandbox ([#473](https://github.com/SMK1085/paigasus-helikon/pull/473))

## [0.5.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.5.5...paigasus-helikon-tools-v0.5.6) - 2026-12-13

### Fixed

- *(tools)* SMA-938 replace the deprecated rustls ServerConfig builder in the forkd tls test ([#467](https://github.com/SMK1085/paigasus-helikon/pull/467))

## [0.5.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.5.4...paigasus-helikon-tools-v0.5.5) - 2026-12-08

### Other

- updated the following local packages: paigasus-helikon-core

## [0.5.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.5.3...paigasus-helikon-tools-v0.5.4) - 2026-12-07

### Other

- *(deps)* SMA-907 require serde_json 1.0.157 for rustsec-2026-0649 and rustsec-2026-0650 ([#453](https://github.com/SMK1085/paigasus-helikon/pull/453))

### Security

- Require `serde_json` 1.0.157 or later. This addresses RUSTSEC-2026-0649 (deserializing `RawValue` from a map skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input can overflow the stack). With the `raw_value` feature, which axum's `json` feature enables, a request body can make a server crash.
- The new floor does not update an existing lockfile. Run `cargo update -p serde_json@1`, then check that `cargo tree -i serde_json@1` shows 1.0.157 or later. The `@1` excludes an older major version, such as 0.x, if your graph has one. If Cargo reports that the spec is ambiguous, use the package ID that Cargo lists. If a requirement in your graph pins an older version, such as `=1.0.156`, change that requirement and run the update again.

## [0.5.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.5.2...paigasus-helikon-tools-v0.5.3) - 2026-12-07

### Other

- update Cargo.toml dependencies

## [0.5.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.5.1...paigasus-helikon-tools-v0.5.2) - 2026-12-06

### Other

- updated the following local packages: paigasus-helikon-core

## [0.5.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.5.0...paigasus-helikon-tools-v0.5.1) - 2026-12-04

### Other

- updated the following local packages: paigasus-helikon-core

## [0.5.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.8...paigasus-helikon-tools-v0.5.0) - 2026-11-30

### Added

- *(core)* [**breaking**] SMA-882 add a cache hint, cache-write usage and last-call usage ([#424](https://github.com/SMK1085/paigasus-helikon/pull/424))

### Upgrade notes

Requires paigasus-helikon-core 0.9. No change to this crate's API.

## [0.4.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.7...paigasus-helikon-tools-v0.4.8) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.6...paigasus-helikon-tools-v0.4.7) - 2026-11-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.5...paigasus-helikon-tools-v0.4.6) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.4...paigasus-helikon-tools-v0.4.5) - 2026-11-28

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.3...paigasus-helikon-tools-v0.4.4) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.2...paigasus-helikon-tools-v0.4.3) - 2026-11-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.1...paigasus-helikon-tools-v0.4.2) - 2026-11-22

### Other

- *(providers)* SMA-845 state the provenance of wire-format fixtures ([#384](https://github.com/SMK1085/paigasus-helikon/pull/384))

## [0.4.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.4.0...paigasus-helikon-tools-v0.4.1) - 2026-11-21

### Other

- updated the following local packages: paigasus-helikon-core

## [0.4.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.3.0...paigasus-helikon-tools-v0.4.0) - 2026-11-21

### Added

- *(core)* [**breaking**] SMA-830 let a tool declare a provider tool type ([#374](https://github.com/SMK1085/paigasus-helikon/pull/374))

### Upgrade notes

- Requires `paigasus-helikon-core` 0.8 (`ToolDef` is now `#[non_exhaustive]`; see the core CHANGELOG).

## [0.3.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.26...paigasus-helikon-tools-v0.3.0) - 2026-11-21

### Breaking changes

- This version replaces `0.2.26`. Version `0.2.26` requires `paigasus-helikon-core` 0.7, but it was released as a patch, so `cargo update` gave it to users who stay on core 0.6. Version `0.2.26` is yanked. The content of this version is the same as `0.2.26`.
- This version requires `paigasus-helikon-core` 0.7. If you stay on core 0.6, use `0.2.25`, the last version for core 0.6. A requirement cannot select a version below its minimum, so if your requirement is higher than `0.2.25` (for example a requirement that `cargo add` wrote for a yanked version), change it to `"0.2.25"` first, then run `cargo update`.
- If you already use core 0.7, change your requirement on `paigasus-helikon-tools` to `"0.3"`. If you do not, and your requirement allows the core 0.6 versions (for example `"0.2"`), `cargo update` moves you back to the core 0.6 build after the yank, and your build has two copies of core.

## [0.2.26](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.25...paigasus-helikon-tools-v0.2.26) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.25](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.24...paigasus-helikon-tools-v0.2.25) - 2026-11-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.24](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.23...paigasus-helikon-tools-v0.2.24) - 2026-11-12

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.23](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.22...paigasus-helikon-tools-v0.2.23) - 2026-11-07

### Other

- update Cargo.toml dependencies

## [0.2.22](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.21...paigasus-helikon-tools-v0.2.22) - 2026-09-27

### Fixed

- *(tools)* SMA-710 stop the process group before the timeout kill ([#275](https://github.com/SMK1085/paigasus-helikon/pull/275))

## [0.2.21](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.20...paigasus-helikon-tools-v0.2.21) - 2026-09-06

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.20](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.19...paigasus-helikon-tools-v0.2.20) - 2026-09-05

### Other

- *(tools)* SMA-615 assert host backend cwd pinning on every platform ([#238](https://github.com/SMK1085/paigasus-helikon/pull/238))

## [0.2.19](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.18...paigasus-helikon-tools-v0.2.19) - 2026-09-05

### Added

- *(tools)* SMA-613 kill the whole process subtree on a windows exec timeout ([#236](https://github.com/SMK1085/paigasus-helikon/pull/236))

## [0.2.18](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.17...paigasus-helikon-tools-v0.2.18) - 2026-09-05

### Added

- *(tools)* SMA-614 give windows children 8 default env vars, not just PATH ([#234](https://github.com/SMK1085/paigasus-helikon/pull/234))

## [0.2.17](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.16...paigasus-helikon-tools-v0.2.17) - 2026-09-05

### Fixed

- *(tools)* SMA-569 report exit_code None on every timeout path ([#230](https://github.com/SMK1085/paigasus-helikon/pull/230))

## [0.2.16](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.15...paigasus-helikon-tools-v0.2.16) - 2026-08-23

### Other

- *(workflows)* SMA-581 gate the published markdown surfaces with markdownlint-cli2 ([#220](https://github.com/SMK1085/paigasus-helikon/pull/220))

## [0.2.15](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.14...paigasus-helikon-tools-v0.2.15) - 2026-08-22

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.14](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.13...paigasus-helikon-tools-v0.2.14) - 2026-08-22

### Fixed

- *(providers)* SMA-533 add a cross-provider stream conformance suite and fix the responses finish reason ([#211](https://github.com/SMK1085/paigasus-helikon/pull/211))

## [0.2.13](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.12...paigasus-helikon-tools-v0.2.13) - 2026-08-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.12](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.11...paigasus-helikon-tools-v0.2.12) - 2026-08-14

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.11](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.10...paigasus-helikon-tools-v0.2.11) - 2026-07-18

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.10](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.9...paigasus-helikon-tools-v0.2.10) - 2026-07-07

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.9](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.8...paigasus-helikon-tools-v0.2.9) - 2026-06-29

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.8](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.7...paigasus-helikon-tools-v0.2.8) - 2026-06-24

### Added

- *(tools)* SMA-447 reap orphaned forkd microVMs via reconcile() ([#118](https://github.com/SMK1085/paigasus-helikon/pull/118))

## [0.2.7](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.6...paigasus-helikon-tools-v0.2.7) - 2026-06-23

### Added

- *(tools)* SMA-437 enforce forkd microVM egress + add live-KVM validation harness ([#114](https://github.com/SMK1085/paigasus-helikon/pull/114))

## [0.2.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.5...paigasus-helikon-tools-v0.2.6) - 2026-06-21

### Added

- *(tools)* SMA-416 add forkd microVM ExecutionBackend skeleton + spike note ([#107](https://github.com/SMK1085/paigasus-helikon/pull/107))

## [0.2.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.4...paigasus-helikon-tools-v0.2.5) - 2026-06-20

### Added

- *(core)* SMA-403 add runcontext ephemeral constructor and dependency setters ([#105](https://github.com/SMK1085/paigasus-helikon/pull/105))

## [0.2.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.3...paigasus-helikon-tools-v0.2.4) - 2026-06-20

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.2...paigasus-helikon-tools-v0.2.3) - 2026-06-18

### Added

- *(core)* SMA-414 add operator-aware deny matching, destructive breaker, and output redaction ([#101](https://github.com/SMK1085/paigasus-helikon/pull/101))

## [0.2.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.1...paigasus-helikon-tools-v0.2.2) - 2026-06-17

### Added

- *(tools)* SMA-426 add macOS Seatbelt ExecutionBackend for Bash ([#99](https://github.com/SMK1085/paigasus-helikon/pull/99))

### Added

- *(tools)* SMA-426 add a macOS Seatbelt `OsSandboxBackend` (via `sandbox-exec`) behind the existing `os-sandbox` feature — write-focused OS containment (deny-by-default; writes outside the sandbox root denied at the OS layer; reads unrestricted; all-or-nothing network), same API as the Linux backend.

## [0.2.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.2.0...paigasus-helikon-tools-v0.2.1) - 2026-06-17

### Other

- updated the following local packages: paigasus-helikon-core

## [0.2.0](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.1.6...paigasus-helikon-tools-v0.2.0) - 2026-06-17

### Added

- *(tools)* [**breaking**] SMA-413 add pluggable ExecutionBackend with Host and OS-sandbox backends ([#95](https://github.com/SMK1085/paigasus-helikon/pull/95))

## [0.1.6](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.1.5...paigasus-helikon-tools-v0.1.6) - 2026-06-16

### Other

- *(repo)* SMA-424 refresh crate READMEs to match the shipped surface ([#93](https://github.com/SMK1085/paigasus-helikon/pull/93))

## [0.1.5](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.1.4...paigasus-helikon-tools-v0.1.5) - 2026-06-16

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.4](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.1.3...paigasus-helikon-tools-v0.1.4) - 2026-06-15

### Other

- updated the following local packages: paigasus-helikon-core

## [0.1.3](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.1.2...paigasus-helikon-tools-v0.1.3) - 2026-06-14

### Added

- *(core)* SMA-418 add atomic increment_u64_if_below for exact max_uses cap ([#80](https://github.com/SMK1085/paigasus-helikon/pull/80))

## [0.1.2](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.1.1...paigasus-helikon-tools-v0.1.2) - 2026-06-14

### Added

- *(tools)* SMA-417 finish WebFetch SSRF hardening + WebSearch domain filter ([#78](https://github.com/SMK1085/paigasus-helikon/pull/78))

## [0.1.1](https://github.com/SMK1085/paigasus-helikon/compare/paigasus-helikon-tools-v0.1.0...paigasus-helikon-tools-v0.1.1) - 2026-06-14

### Added

- *(tools)* SMA-412 add WebFetch + WebSearch network tools ([#76](https://github.com/SMK1085/paigasus-helikon/pull/76))

## [0.1.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-tools-v0.1.0) - 2026-06-13

### Added

- *(tools)* SMA-328 sandboxed filesystem and process tools — `Sandbox` (cap-std), `ReadTool`, `WriteTool`, `EditTool`, `BashTool`; new `ToolError::Denied` boundary-violation error.

## [0.0.0](https://github.com/SMK1085/paigasus-helikon/releases/tag/paigasus-helikon-tools-v0.0.0) - 2026-05-17

### Added

- *(mcp,tools)* SMA-304 add mcp and tools stub crates

### Other

- SMA-307 automated versioning with release-plz ([#5](https://github.com/SMK1085/paigasus-helikon/pull/5))
- SMA-305 build, test, clippy, fmt + doc-coverage matrix ([#2](https://github.com/SMK1085/paigasus-helikon/pull/2))
