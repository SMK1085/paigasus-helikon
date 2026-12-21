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
  `sudo -u root rm x`, and `env -S sudo -g wheel rm x` runs `sudo -g wheel rm x`.
- Wrappers in a value can be nested: `env -S 'sudo -u root timeout -k 3s 5m rm x'`.

## Non-goals

- The quotes, escapes and variables of `env -S`. The value is still split only at
  spaces and tabs. This stays a documented limit.
- The value of `env -a`. It is only the `$0` of the program.
- A split value that starts with one more joined `-S`, in a part, such as
  `env -S '-S-Ssudo rm x'` (see "A joined `-S` in a part").

## Anti-goals

- A wider allow result for any line.
- A lost deny match or guard match, compared with the parser of today.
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

The name comes from the `WRAPPERS` list, so it does not borrow from the value. This is
necessary, because a joined value (`-S'sudo rm'`) lives only in `step`. The helper
`wrapper_name(word: &str) -> Option<&'static str>` gives the entry, and `is_wrapper`
uses it.

`step`, `push`, `start` and `add_wrapper` use `name` in place of `words[wrapper]`.

### A wrapper in a part

In the last branch of `step`, for a part that is a wrapper in the Normal state:

1. Do what the parser does today: add the reading with the wrapper as the program, and
   send the state to `done`.
2. Push `start(place.at, name, false)` to the next states.

The new state is not main. So the main reading, and thus `resolve_command`, do not
change. The new state reads the next parts. If it is still live when the parts end,
`read_parts` sends it on to the next words, as it does today for each live state.

`removed` does not change. It holds only full words. The name of the wrapper in the
part is in `command_names` already, because it is a reading.

When the words end, a live state adds its wrapper as a reading. For a wrapper in a part,
the reading (`at`, name) is there already from step 1, so `add` changes nothing.

### A joined `-S` in a part

`env -S '-Stimeout 5s rm -rf /'` runs `timeout 5s rm -rf /`. The part `-Stimeout` has a
joined split value, and the walk reads this value with `add_value`, as one word. It gives
the reading `timeout`, and then `5s` ends the `env` state. So `rm` is lost for the same
reason. The same applies to a part `-S` with the next part as its value
(`env -S '-S timeout 5s rm -rf /'`).

When the role is `Split`, the value is in a part, and the value is a wrapper, the walk
also pushes `start(place.at, name, false)`. This is one check and no recursion.

A value that is itself an option (`-S-Ssudo`) stays unread. To read it, the walk must
parse the word again for each joined `-S`, and `-S-S-S…` then costs quadratic work. This
goes to the limits page.

### Why the work stays linear

- States merge by name, kind and operand mark. There are eight names, so the number of
  states for each word or part stays constant.
- Each part is still read once.
- Readings are unique by (`at`, program). For one value, only the first reading and the
  readings for `rm`, `tee`, `dd` and the shells copy the parts after them. This is still
  a constant number of copies for each value.

### Why no result of today is lost

The set of states and the set of readings only grow. Two merged states have the same
name, kind and operand mark, so they read the next words in the same way. A new reading
can move the full arguments from a later `rm`, `tee` or `dd` reading to an earlier one.
The rule of SMA-971 covers this: the earlier reading has all the later words, and it gets
the parts of the later reading as extra candidates for the guards.

## Which results change

| Line | Programs today | Programs after |
| -- | -- | -- |
| `env -S 'sudo rm -rf /'` | `env`, `sudo` | `env`, `sudo`, `rm` |
| `env -vS 'timeout 5 rm -rf /'` | `env`, `timeout` | `env`, `timeout`, `rm` |
| `env -S 'sudo -u' root rm x` | `sudo`, `root` | `sudo`, `root`, `rm` |
| `env -S 'sudo echo' echo` | `sudo`, `echo` | `sudo`, `echo` |

An allow rule can get narrower. For example, rules for `env` and `sudo` allow
`env -S 'sudo rm x'` today. After the change, they do not, because `rm` is not allowed.

Known false matches stay: in `env -S 'sudo -u' root rm x`, the `env` state still reads
`root` as a program. It is a reading of today, so it stays.

## Tests

Write the tests first and see them fail.

- **`wrapper_walk.rs`:** the rows of the table above; nested wrappers in one value; a
  wrapper whose options or duration continue in the words after the value; the joined
  forms `-S'sudo rm x'` and `--split-string=sudo rm x`; `-S` and `-Stimeout` in a part.
  Each of the eight wrappers in a value, followed by its arguments and `rm`, gives `rm`.
- **`command_match.rs`:** `resolve_command` gives the same main reading as today for
  each row. `command_names` gives each expected name.
- **`permission.rs`:** the guard and the deny rule match each line of the acceptance
  criteria. The guard also matches `env -S 'sudo rm -rf' /`, `env -S 'sudo tee /etc/passwd'`
  and `env -S "nice dd of=/dev/sda"`. A deny rule for `rm` matches
  `env -S 'sudo sh -c' 'rm x'`. An allow rule for `echo` alone still does not allow
  `env -S 'sudo echo' echo`.
- **Linear time:** 100 000 repeats, with the same time limit as the tests of today, of
  `sudo ` in one value, of `-S 'sudo -u' ` as words, of `-S 'sudo rm -x' ` as words, and
  of `-Ssudo ` in one value.
- **Oracle:** `no_match_of_today_is_lost` must have no failure. The change only adds
  readings, so the exception counts can only go down. If a count changes, review the
  moved lines and update the pinned table.
- **`BashTool`** (`paigasus-helikon-tools/tests/exec_backend.rs`): a deny list `rm`
  blocks `env -S 'sudo rm x'`. An allow list `env`, `sudo` denies it.

## Documentation

- `docs/book/src/concepts/permissions-guardrails-hooks.md`: in the limit on `env -S`,
  remove the sentence about a wrapper in the value and the reference to SMA-984. Add the
  limit on `-S-S`. Keep the limit on quotes, escapes and variables.
- `core` and `tools` changelogs, `[Unreleased]`: upgrade notes for the new deny and guard
  matches, and for the narrower allow result.
- No README change, because the public API does not change.

## Parallel work

SMA-985 changes rows of the `sudo` option table, and it is not merged. The two changes do
not depend on each other in code. Both can change the pinned oracle counts, the
changelogs and the book page. The branch that merges second must rebase, run the oracle
test again and review the counts.

## Release

Type `fix(core)`. No public item is added or removed. No manual version bump.
