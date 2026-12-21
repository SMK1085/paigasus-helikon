# SMA-984: read a wrapper inside an `env -S` value

Linear: SMA-984. Related: SMA-971 (PR #511, merged), whose final review found this gap.
SMA-985 changes the `sudo` option table at the same time (see "Parallel work").

## Intent

GNU `env -S` splits its value and runs the parts. The walk in
`crates/paigasus-helikon-core/src/command_match/wrapper_walk.rs` reads the parts as the
next words of `env`. But `step` removes a wrapper only when it is a full word
(`is_wrapper(word) && !is_part`). A part such as `sudo` is read as the program, and the
walk skips the parts after it. So `env -S 'sudo rm -rf /'` gives `sudo` and `env`, and
not `rm`. The guard and a deny rule for `rm` do not match.

The gap is not new: the parser before SMA-971 also missed this line.

## Goals

- The guard matches `env -S 'sudo rm -rf /'` and `env -vS 'timeout 5 rm -rf /'`.
- A deny rule for `rm` matches `env -S 'sudo rm x'`.
- The wrapper stays active after the value. `env -S 'sudo -u' root rm x` runs
  `sudo -u root rm x`, and `env -S timeout 5s rm x` runs `timeout 5s rm x`.
- Wrappers in a value can be nested: `env -S 'sudo -u root timeout -k 3s 5m rm x'`.
- A nested `-S` is read again too. GNU `env` 9.4 and the `env` of macOS both run the
  program for `env -S '-S -u x rm x'`, `env -S '-S-u x rm x'`, `env -S-S-Srm x` and
  `env -S '-Stimeout 5s rm x'`. Today the parser misses `rm` in each of them.

## Non-goals

- The quotes, escapes and variables of `env -S`, and a split at a newline, `\v`, `\f` or
  `\r`. The value is still split only at spaces and tabs. So the guard still misses
  `env -S 'sudo sh -c "rm -rf /"'`. This is a different cause: the split, not the walk.
  A new split also changes parts of today, so the "only added" rule below cannot hold for
  it. The issue is SMA-999.
- The value of `env -a`. It is only the `$0` of the program.

## Anti-goals

- A wider allow result for any line.
- A lost program name or guard match, compared with the parser of today. This is strict:
  it also applies to lines that the real `env` rejects.
- Work that is not linear in the length of the line.
- A change of the public API, or of the result of `resolve_command`.

## Approaches

- **A. Keep the reading of today, and also start the wrapper (selected).** A wrapper in
  a part still gives a reading with the wrapper as the program, and the `env` state
  still continues after the value. In addition, the walk starts a state for the new
  wrapper. The change only adds states and readings. So no allow rule can get wider and
  no deny match can get lost. The cost is an extra reading: `env -S 'sudo rm x'` also
  gives `sudo`.
- **B. Remove the wrapper, as for a full word.** This is the same rule for words and for
  parts. But it removes a reading of today. An allow rule for `echo` alone does not allow
  `env -S 'sudo echo' echo` today, because `sudo` is a reading. With B, the only readings
  are `echo` and `echo`, so the rule allows the line. This breaks an acceptance criterion.
- **C. Build the text after the split and resolve it again.** This is close to what `env`
  does. But each `-S` in a line copies the remaining words, so many `-S` options give
  quadratic work. A cap on the depth can be bypassed.

## Design

All parser changes are in `wrapper_walk.rs`, and one helper is in `command_match.rs`.

### The state holds the name of its wrapper

Today a state holds only the word index of its wrapper, and it reads the name from
`words`. A part has no word index. So `State` gets a field `name: &'static str`, and
`wrapper` stays the index for the reading. For a wrapper in a part, `wrapper` is the
index of the word that holds the value.

The name comes from the `WRAPPERS` list, so it does not borrow from the value. The helper
`wrapper_name(word: &str) -> Option<&'static str>` gives the entry, and `is_wrapper`
uses it. `step`, `push`, `start` and `add_wrapper` use `name` in place of
`words[wrapper]`.

### A wrapper in a part

In the last branch of `step`, for a part that is a wrapper in the Normal state:

1. Do what the parser does today: add the reading with the wrapper as the program, and
   send the state to `done`.
2. Push `start(place.at, name, false)` to the next states.

The new state is not main, so the result of `resolve_command` does not change. It reads
the next parts. If it is still live when the parts end, `read_parts` sends it on to the
next words, as it does today for each live state.

`removed` does not change. It holds only full words. The name of the wrapper in the part
is in `command_names` already, because it is a reading.

### A nested `-S`

A part has no space, so a split value in a part is one part. `env` puts it in the place
of the option and reads it again. The walk does the same:

- **Separate (`-S` and then the part `P`):** keep the reading and the state of today, and
  also apply `step` to `P` with the state after the value.
- **Joined (`-SP`):** keep the reading and the state of today for the first level, and
  also read `P` as a part. `P` can be `-SQ`, so this is a loop and not a recursion.

This covers a wrapper, an option, an assignment and a program in the value with one rule.

Two rules keep the loop linear for `-S-S-S…`. First, `OptionWord::joined` borrows from
the word (`Option<&str>`), so a level copies nothing. Second, only the first level adds
the reading of today. The levels below it start with `operand: false`, so they add no
reading for an option word. This is correct, because `env` reads an option only when no
operand came before it.

### The arguments of a reading in a value

Today `Walker::add` keeps one reading for each (`at`, program), and it copies the parts
after the program for some readings (`copied_at`, `ARG_PROGRAMS`). All parts of a value
have the same `at`. With the new states, this has two defects:

- **A hidden shell payload.** Only the first `-c` of a shell counts. The line
  `env -S '--x nohup -u sh -u -c sh -c' 'A=1 rm -rf /'` gives `sh` with the payload
  `A=1 rm -rf /` today, so the guard matches. The new `nohup` state finds the first `sh`,
  whose first `-c` has the payload `sh`. The second `sh` is then a duplicate, and `rm` is
  lost.
- **Lost arguments.** For `env -S 'sudo git push --force'`, `sudo` gets the only copy.
  Then `git` is the last entry of `resolve_all`, but it has no arguments. The doc comment
  of `resolve_all` says that the last entry has them.

So the walk stores positions, and the arguments are built after it:

- A reading stores how many parts come after its program. Each split value of a word is a
  suffix of that word. So this count gives the same parts for each way to read the word.
- `resolve_readings` builds the parts for each reading that gets all its arguments (the
  first `rm`, `tee` and `dd` of each group, the main reading and the last reading), and
  for each later `rm`, `tee` and `dd` reading, as today. `copied_at` and `ARG_PROGRAMS`
  go away.
- A shell reading in a value is unique by (`at`, program, next `-c` part). It keeps only
  this `-c` part and the part after it. `read_parts` finds the next `-c` of each part in
  one pass from right to left.

Other programs stay unique by (`at`, program). For `rm`, `tee` and `dd`, the first reading
has all the arguments of a later one, so nothing is lost.

### Why the work stays linear

- States merge by name, kind and operand mark. There are eight names, so the number of
  states for each word or part stays constant.
- Each part is read a constant number of times for each state, and the loop for a nested
  `-S` reads each character of the part once.
- At most eight readings of a segment get all their arguments. For one value, one `rm`,
  one `tee` and one `dd` reading copy the parts after them.
- A shell reading copies at most two parts, and each `-c` part gives at most one reading
  for each of the four shells.

### Why no result of today is lost

Each state and each program name of today stays. The new steps only add. Two merged states
have the same name, kind and operand mark, so they read the next words in the same way.
A merge can move a wrapper reading to a later `at`, but its name stays. A shell keeps each
payload of today, because the `-c` part is in its key.

The allow side follows from this. An allow result needs each program to be allowed, and
no program name of today is lost. So an `AllowRule` or a `BashTool` allow list can only get
narrower. For most changed lines, an `AllowRule` did not match before, because a wrapper is
a program already. There are a few exceptions with a nested `-S`. Example: an allow rule
for `echo` matches `env -S '-Secho -u' x echo` today. After the change, `x` is also a
possible program, so the rule does not match. This agrees with the result of today for
`env -S 'echo -u' x echo`.

## Which results change

| Line | Programs today | Programs after |
| -- | -- | -- |
| `env -S 'sudo rm -rf /'` | `env`, `sudo` | `env`, `sudo`, `rm` |
| `env -vS 'timeout 5 rm -rf /'` | `env`, `timeout` | `env`, `timeout`, `rm` |
| `env -S 'sudo -u' root rm x` | `sudo`, `root` | `sudo`, `root`, `rm` |
| `env -S timeout 5s rm x` | `timeout`, `5s` | `timeout`, `5s`, `rm` |
| `env -S '-S -u x rm x'` | `env`, `-u`, `x` | `env`, `-u`, `x`, `rm` |
| `env -S-S-Srm x` | `env`, `-Srm`, `x` | `env`, `-Srm`, `x`, `rm` |
| `env -S 'sudo echo' echo` | `sudo`, `echo` | `sudo`, `echo`, `echo` |

The "Programs today" column comes from a run of the parser at `f3faa610`. Some runs used
`rm -rf /` in place of `rm x`. The "Programs after" column is the expected result. The order
of the entries can be different.

The argument lists of `resolve_all` can also change. For `env -S 'sudo git push --force'`,
`git` is now the last entry and has `push --force`. `sudo` is not the last entry now, so it
has no arguments.

A `BashTool` allow list can get narrower. For example, the list `env`, `sudo` permits
`env -S 'sudo rm x'` today. After the change, it denies the line, because `rm` is not in
the list.

Known false matches stay: in `env -S 'sudo -u' root rm x`, the `env` state still reads
`root` as a program. It is a reading of today, so it stays.

## Tests

Write the tests first and see them fail.

- **`wrapper_walk.rs`:** the rows of the table above; nested wrappers in one value; a
  wrapper whose options or duration continue in the words after the value; the joined
  forms `-S'sudo rm x'` and `--split-string=sudo rm x`; each nested `-S` form. Each of the
  eight wrappers in a value, followed by its arguments and `rm`, gives `rm`.
- **`command_match.rs`:** `resolve_command` gives the same result as today for each row.
  For `env -S 'sudo git push --force'`, the last entry is `git` with `push`, `--force`.
- **`permission.rs`:** the guard and the deny rule match each line of the acceptance
  criteria and each nested `-S` form. The guard also matches `env -S 'sudo rm -rf' /`,
  `env -S 'sudo tee /etc/passwd'` and `env -S 'nice dd of=/dev/sda'`. A deny rule for `rm`
  matches `env -S 'sudo sh -c' 'rm x'` and `env -S 'sudo -h sh -p -c sh -c' 'rm x'`. The
  line with the hidden payload above still matches the guard. An allow rule for `echo`
  does not allow `env -S 'sudo echo' echo`.
- **Linear work:** 100 000 repeats in one value of `sudo `, of `-Ssudo `, of `sh -c `, and
  of all eight wrappers with unknown options; one part `-S-S-S…`, also after `A=1 `; and as
  words `-S 'sudo -u' ` and `-S 'sudo rm -x' `. Check the number of readings and of copied
  parts, not only that the test ends.
- **Oracle of SMA-971:** `no_match_of_today_is_lost` must have no failure. It compares with
  the parser before SMA-971, and it has no value with a wrapper and arguments. So it is
  necessary but not sufficient. The exception counts can only go down. If a count changes,
  review the moved lines and update the pinned table.
- **New generated test against the model of the real wrappers:** build `env -S` values from
  parts such as `-S`, `-u`, `-c`, `sudo`, `nohup`, `env`, `timeout`, `5`, `sh`, `rm`, with
  words after the value. Each program that `real::runs` gives must be in `command_names`.
  Each `rm -rf /` that it gives must match the guard.
- **One comparison with the walk of today:** before the PR, run generated lines through the
  parser of `f3faa610` and through the new parser, in a scratch crate. Check with no
  exceptions: no name is lost, no deny or guard match is lost, no allow list gets wider, and
  `resolve_command` is equal. Put the number of lines and the result in the PR. This is not
  a permanent test, because it needs a copy of the old walk.
- **`BashTool`** (`paigasus-helikon-tools/tests/exec_backend.rs`): a deny list `rm`
  blocks `env -S 'sudo rm x'`. An allow list `env`, `sudo` denies it.

## Documentation

- `docs/book/src/concepts/permissions-guardrails-hooks.md`: in the limit on `env -S`,
  remove the sentence about a wrapper in the value and the reference to SMA-984. Say that
  the split also ignores newlines and the other space characters, with the issue SMA-999. Add
  `env -S 'sudo rm x'` to the examples of more than one possible program.
- `core` changelog, `[Unreleased]`: the new deny and guard matches, and the changed
  arguments of `resolve_all`. `tools` changelog: the new deny matches and the narrower
  allow list.
- Doc comments: `resolve_all`, `Reading`, `Walker::add`, `add_value`, `push` and
  `State::wrapper`.
- No README change, because the public API does not change.

## Parallel work

SMA-985 changes rows of the `sudo` option table, and it is not merged. The two changes do
not depend on each other in code. Both can change the pinned oracle counts, the
changelogs and the book page. The branch that merges second must rebase, run the oracle
test again and review the counts.

## Release

Type `fix(core)`. No public item is added or removed. No manual version bump.
