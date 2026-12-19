# SMA-969: apply the Bash rules to wrappers

Linear: SMA-969. Related: SMA-966 (PR 502, open when this was written).

## Intent

The parser removes wrappers such as `sudo` and `env` to find the real program. When
nothing remains, it drops the segment, and the allow and deny rules do not see it.
But some wrappers run a program on their own. `sudo -s` starts a root shell, and
`env` prints the environment. So an allow rule for `echo` allows
`echo 'id' | sudo -s` in every mode.

A probe on `2a03dbf9` (in the ticket) confirmed the three rows of the ticket table.

## Goals

- A segment with only a wrapper has a program: the wrapper.
- A deny rule or deny list also matches each wrapper that the parser removes. So a
  deny rule for `sudo` matches `sudo -s`, `sudo rm x` and `sudo bash`.
- `BashTool` gives the same results as the rules of `core` for these lines.

## Non-goals

- A change to allow rules for a wrapper with a program. An allow rule for `rm` still
  allows `sudo rm x`.
- Path-qualified names. A deny rule for `sudo` does not match `/usr/bin/sudo -s`,
  as a deny rule for `rm` does not match `/bin/rm`.
- A program in the value of `env -S`, and the other known limits of the parser.
- **Option values that the parser does not know.** The parser skips an option value
  only after some exact short options. After a combined or long option, or after a
  duration with a unit, it takes the value as the program. A probe on `2a03dbf9`
  confirmed this: `echo 'id' | sudo -sp echo` gives `echo`, `echo`, and
  `timeout 5s rm -rf /` gives `5s`. So an allow rule for `echo` still allows the first
  line, and the `rm` guard misses the second one. This gap is older and also affects
  lines with a program. It is a proposed follow-up ticket. The limits page names it.

## Anti-goals

- A breaking change of the public API. `ResolvedCommand` has public fields and is
  not `#[non_exhaustive]`, so a new field is breaking.
- A lost deny match, or a lost guard match.
- An `AllowRule` that allows more than today.

## Approaches

- **A. The last wrapper becomes the program, and deny rules also read the removed
  wrappers (Sven selected this one on 2026-12-19).** It needs one new public
  function in `core`, because `BashTool` is in another crate. The cost: a deny rule
  for `env` or `timeout` also blocks `env FOO=1 make` or `timeout 5 make`.
- **B. The last wrapper becomes the program, and deny rules do not change.** This is
  the smallest change. But `sudo bash` and `sudo rm x` still pass a deny rule for
  `sudo`. This answers the open question of the ticket with "no".
- **C. The allow rules refuse a line that has a dropped segment.** It also refuses
  `echo x; FOO=1`, which the ticket forbids, and it does not repair the deny rules.

## Design

### Parser (`crates/paigasus-helikon-core/src/command_match.rs`)

1. `resolve_segment` moves an index over the words in place of removing them. It
   records the index of the last wrapper, and adds each wrapper to a list. This
   copies no words, so the work stays linear in the length of the line.
2. When no words remain and there was a wrapper, the index goes back to the **last**
   wrapper. The wrapper is the program, and the words after it are the arguments,
   with their candidates. The wrapper also leaves the list, so it is not counted as
   both a removed wrapper and the program.
3. When no words remain and there was no wrapper, the result is `None`, as today.
4. `GuardCommand` (crate-private) gets the field `wrappers: Vec<String>`, in source
   order. `ResolvedCommand` does not change.
5. A new public function gives the names for a deny check:

   ```rust
   /// The program names that a deny rule must check: for each sub-command, the
   /// wrappers that the parser removed and then the program. It contains every
   /// program of `resolve_all`, and it can contain a name more than once. Use it
   /// for deny checks only. For an allow check, use `resolve_all`.
   pub fn command_names(command: &str) -> Vec<String>
   ```

   It uses `resolve_all_for_guard`, so it has the same operator split and the same
   `bash -c` re-entry.

| Segment | Program | Arguments | Removed wrappers |
| -- | -- | -- | -- |
| `sudo -s` | `sudo` | `-s` | none |
| `sudo -u root` | `sudo` | `-u`, `root` | none |
| `env FOO=1` | `env` | `FOO=1` | none |
| `FOO=1 env` | `env` | none | none |
| `nohup sudo -s` | `sudo` | `-s` | `nohup` |
| `sudo env` | `env` | none | `sudo` |
| `sudo rm x` | `rm` | `x` | `sudo` |
| `sudo >out.txt` | `sudo` | none | none |
| `>out.txt`, `FOO=1` | no result | | |

### Rules

- `DenyRule::bash_command` and the `BashTool` deny list use `command_names`.
- `AllowRule::bash_command` and the `BashTool` allow list still use `resolve_all`.
  They change only because `resolve_all` now gives the wrapper-only segments.
- An `AllowRule::bash_command` for a wrapper name continues to match nothing. Without
  this check, a rule for `sudo` has no effect today and starts to allow `sudo -s` in
  every mode. It needs a crate-private function that tells if a name is a wrapper.
- The `BashTool` allow list accepts a listed wrapper. It permits `env` today, and the
  allow list `env` must continue to do so. This difference between the two layers is
  intended. An `AllowRule` skips the mode and `canUseTool`, and the allow list does not.
- The guards need no change in `permission.rs`.

### Which results change

| Line | Rule | Before | After |
| -- | -- | -- | -- |
| `echo 'id' \| sudo -s`, `echo a; env` | allow `echo` (rule and list) | allowed | not allowed |
| `sudo -s`, `sudo rm x` | deny `sudo` (rule and list) | no match | match |
| `env FOO=1 make` | deny `env` (rule and list) | no match | match |
| any wrapper alone, such as `sudo -s` or `env \| grep X` | `BashTool`, an allow list without the wrapper | permitted | denied |
| `sudo >/etc/passwd`, `env >.env` | guard | no match | match |

`AllowRule` results only get narrower. The public `resolve_command` and `resolve_all`
return an entry for a wrapper-only segment, where they returned nothing before.

### Work with PR 502

PR 502 changes `resolve_segment` too. If it merges first, rebase this branch, and:

- Change its parser test: `sudo >/etc/passwd` now gives the program `sudo`.
- An entry with an empty program adds no name to `command_names`. `resolve_all`
  already drops such an entry in PR 502.

If this branch merges first, PR 502 needs the same changes. In that case, this
pipeline run adds a comment with these two points to PR 502.

## Tests

Write the tests first and see them fail.

- **Parser:** each row of the segment table for `resolve_command`. The removed
  wrappers are checked through `command_names`: `nohup sudo -s` gives `nohup`,
  `sudo`; `sudo rm x; ls` gives `sudo`, `rm`, `ls`; `bash -c 'sudo -s'` gives
  `bash`, `sudo`; `>out.txt; FOO=1` gives no names. For each line, `command_names`
  contains every program of `resolve_all`.
- **Parser, existing test:** add `sudo -s)` and `env FOO=1)` to
  `argument_candidates_do_not_change_the_public_result`. Add a linear-time test with
  many repeats of `env `, like the linear-time tests that exist.
- **`AllowRule` for `echo`:** does not match `echo 'id' | sudo -s` or `echo a; env`.
  It still matches `echo a; FOO=1` and `echo a; >out.txt`. An `AllowRule` for `rm`
  still matches `sudo rm x`. An `AllowRule` for `sudo` does not match `sudo -s`, and
  one for `env` does not match `env`.
- **`DenyRule` for `sudo`:** matches `sudo -s`, `sudo rm x`, `nohup sudo -s`,
  `sudo env`, `bash -c 'sudo -s'`. It does not match `echo sudo`. A `DenyRule` for
  `rm` still matches `sudo rm x`. A `DenyRule` for `env` matches `env FOO=1 make`.
- **Guard:** `sudo >/etc/passwd` and `env >.env` match. `env >/dev/null` does not.
- **`BashTool`:** use a backend that records the command and starts no process, as
  `MockBackend` in `crates/paigasus-helikon-tools/tests/exec_backend.rs` does. On the
  code of today these lines are permitted, so a real backend starts `sudo` when the
  test must fail. Each "denied" test checks for `ToolError::Denied` and that the
  backend saw no command.
  - Allow list `echo`: both lines of the ticket are denied. `echo ok; FOO=1` and
    `echo ok; >out.txt` are permitted.
  - Allow list `rm`: `sudo rm x` is permitted, as today.
  - Allow list `env`: `env` is permitted, as today.
  - Deny list `sudo`: `sudo -s` and `sudo rm x` are denied.
  - Deny list `env`: `env FOO=1 make` is denied.

## Documentation

- `docs/book/src/concepts/permissions-guardrails-hooks.md`, "Operator-aware deny
  matching" and "Allow rules": the new rule for wrappers, the effect on a deny rule
  for `env`, that an allow rule for a wrapper name matches nothing, and that an allow
  rule for `rm` also allows `sudo rm x`.
- The same page, limits: path-qualified names, `env -S` and unknown option values,
  with the effect on allow rules.
- `crates/paigasus-helikon-tools/README.md`: the paragraph on `deny_commands` and
  `allow_commands`.
- The doc comments of `resolve_command`, `resolve_all` (with a pointer to
  `command_names`), `WRAPPERS`, `ResolvedCommand::program`, `DenyRule::bash_command`,
  `AllowRule::bash_command`, `deny_commands`, `allow_commands` and `BashTool`.
- Upgrade notes under `[Unreleased]` in `crates/paigasus-helikon-core/CHANGELOG.md`
  and `crates/paigasus-helikon-tools/CHANGELOG.md`: the rows of "Which results
  change", and the new entries from `resolve_command` and `resolve_all`.

## Release

Type `fix(core)`. The public API only grows, so this is not breaking. No manual
version bump: both crates are released, and release-plz updates `tools` with `core`.
The rule in `CLAUDE.md` about new `core` API in the same PR applies only to a PR that
bumps a version by hand.
