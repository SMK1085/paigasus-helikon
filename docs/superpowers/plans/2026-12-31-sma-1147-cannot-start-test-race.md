# SMA-1147 `cannot_start` Test Race Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the unit test `cannot_start_works_without_memory` stable, and make it fail for an
allocation of each size in `cannot_start`.

**Architecture:** The child branch of the test forks. The forked process has one thread; it sets
the limit, uses all memory and calls `cannot_start`. The middle process waits and exits with the
same code. Only test code and comments change.

**Tech Stack:** Rust, `libc` (`fork`, `alarm`, `malloc`, `waitpid`), libtest, Docker for Linux runs.

**Spec:** `docs/superpowers/specs/2026-12-31-sma-1147-cannot-start-test-race-design.md`. Read it
first. Its appendix has the scripts and the commands for the loops.

## Global Constraints

- Change one source file only: `crates/paigasus-helikon-tools/src/exec/ns/init/harden.rs`.
- No change to the behaviour of product code. The only product edit is the doc comment of
  `cannot_start`.
- No change to the five other tests that use `run_again`.
- No helper function for the fork.
- The fallback exit code of the middle process is `99`. The time limit is `alarm(30)`.
- A comment names no libtest line number.
- Each `unsafe` block has a `// SAFETY:` comment, as in the rest of the file.
- Code comments use short, plain sentences, as in the rest of the file.
- The `ns` module is Linux-only. The macOS host does not compile it. All builds, clippy and tests
  of this change run in a Linux container, with `RUSTUP_TOOLCHAIN` set and as uid 1500.
- Commit messages: `<type>(tools): SMA-1147 <lowercase message>`, with the trailer
  `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`. Use explicit paths with `git add`.
  Do not use `git add -A`.
- Do not run a git command that moves HEAD or changes the branch.

## Environment (exists already)

- Worktree: `/Users/smaschek/dev/paigasus/paigasus-helikon/.claude/worktrees/sma-1147`.
- Scratchpad on the host: `S=/private/tmp/claude-501/s/520275253295/scratchpad`. It has `loop.py`,
  `load.sh`, `delay.c`, `variant.py`, and `harden.orig.rs` (the file before the change).
- `$S/sma1147-repro` is a copy of the tree. The containers mount it at `/src` and `$S` at `/s`.
- Containers (stopped; start with `docker start`): `sma1147-a` (Rust 1.95.0) and `sma1147-b`
  (Rust 1.101.0). Each has `CARGO_TARGET_DIR=/target`, `RUSTUP_TOOLCHAIN`, user `t` (uid 1500).
- `/out/orig` in each container is the test binary of the code before the change. `/out/delay.so`
  and `/out/delay2.so` exist; `delay2.so` is the build of the current `delay.c`.
- To build the worktree state in a container, copy the file into the tree copy first:
  `cp <worktree>/crates/paigasus-helikon-tools/src/exec/ns/init/harden.rs $S/sma1147-repro/crates/paigasus-helikon-tools/src/exec/ns/init/harden.rs`.
- Build a test binary: `docker exec -u t <c> cargo test -p paigasus-helikon-tools --all-features
  --lib --no-run`. The output line `Executable ... (/target/debug/deps/paigasus_helikon_tools-<hash>)`
  gives the path. Copy it to `/out/<name>`.
- `load.sh` in `$S` has `--timeout 300s`. Change it to `--timeout 0` (spec appendix) before use.

## Review Focus

- A forked process that blocks: the test must fail in about 30 s with exit code 99 and the wait
  status on stderr. It must not hold the job. Task 2, Step 6 checks this.
- A good run must give exactly one line on stderr. The middle process and libtest must add none.
  The outer assertion of the test checks this in each run.
- A fork that fails (`pid < 0`) must be a test failure, not a pass. Checked by reading; no test.
- The forked process must not return into the harness. Checked by reading: nothing follows
  `cannot_start` in that block.
- An allocation of 50, 100 or 600 bytes in `cannot_start` must fail the test. Task 2, Step 7.

---

### Task 1: Fork the limited process and drain each cache list

**Files:**

- Modify: `crates/paigasus-helikon-tools/src/exec/ns/init/harden.rs` (the test
  `cannot_start_works_without_memory`, the doc comment of `run_again`, the doc comment of
  `cannot_start`)

**Interfaces:**

- Consumes: `super::super::wait_for(pid: libc::pid_t) -> io::Result<(libc::pid_t, libc::c_int)>`,
  `exit(code: libc::c_int) -> !`, `apply_child_limits`, `cannot_start`, `CANNOT_START`, `CHILD`.
- Produces: the test binary that Task 2 measures. No new item.

The test exists and its outer assertions do not change, so there is no new failing test to write.
The mutations in Task 2 show that the new test catches an allocation of each tested size. For the
other sizes, the drain in 16-byte steps is the reason. Result: the
old test caught the 50-byte mutation too (200 of 200 runs), so no run shows the drain gap.

- [ ] **Step 1: Change the `CHILD` branch of `cannot_start_works_without_memory`**

  The branch does this, in this order:

  1. `let pid = unsafe { libc::fork() };` and `assert!(pid >= 0, "{}", io::Error::last_os_error());`.
  2. `if pid == 0 { ... }`, the forked process:
     - `unsafe { libc::alarm(30) };` first.
     - `apply_child_limits(&limits, 64, 64)` with `address_space_bytes: Some(1)`, as today.
     - One drain loop over two ranges of sizes: the powers of two from `1 << 20` down to
       `1 << 11`, then each multiple of 16 from 1040 down to 16. For each size, `malloc` until
       NULL, with `std::hint::black_box` as today.
     - `cannot_start("execve", &io::Error::from_raw_os_error(libc::ENOENT));` as the last
       statement of the block.
  3. After the block, the middle process: `let (_, status) = super::super::wait_for(pid).unwrap();`.
     If `libc::WIFEXITED(status)`, `exit(libc::WEXITSTATUS(status))`. Otherwise
     `eprintln!("the forked process ended with the wait status {status}");` and `exit(99)`.

  Comments to add in the branch, in substance:
  - Why the fork: libtest runs the test on a second thread, and its main thread allocates after it
    starts the test. A forked process has one thread only.
  - Why the alarm: a blocked process ends after 30 s, and the test fails.
  - Why the 16-byte steps: the cache of the thread has one list for each chunk size in steps of
    16 bytes, and `malloc` does not split such a chunk.

  The outer part (`run_again`, the two `assert_eq!`) stays as it is.

- [ ] **Step 2: Add one sentence to the doc comment of `run_again`**

  Substance: the child has the main thread of libtest too. A child branch that removes a resource
  which that thread needs must fork first, as `cannot_start_works_without_memory` does.

- [ ] **Step 3: Correct the doc comment of `cannot_start`**

  Replace "This allocates nothing, because a limit can stop every allocation." Substance of the
  new text: this needs no allocation, because a limit can stop every allocation. glibc
  `strerror_r` can try a small `malloc` for its message catalog, and it continues when that fails.

- [ ] **Step 4: Format on the host**

  Run: `cargo fmt --all -- --check` in the worktree.
  Expected: no output, exit code 0. If it fails, run `cargo fmt --all` and check again.

- [ ] **Step 5: Clippy and the six tests in each container**

  Copy `harden.rs` into the tree copy (see Environment). For `c` in `sma1147-a`, `sma1147-b`:

  ```sh
  docker start $c
  docker exec -u t $c sh -c 'id -u; rustc --version'
  docker exec -u t $c cargo clippy -p paigasus-helikon-tools --all-features --all-targets -- -D warnings
  docker exec -u t $c cargo test -p paigasus-helikon-tools --all-features --lib harden
  ```

  Expected: uid `1500`; `rustc 1.95.0` and `rustc 1.101.0`; clippy with no warning; the test run
  shows `cannot_start_works_without_memory ... ok` and the five other `run_again` tests `ok`, with
  0 failed.

- [ ] **Step 6: Commit**

  ```bash
  git add crates/paigasus-helikon-tools/src/exec/ns/init/harden.rs
  git commit -m "test(tools): SMA-1147 fork the limited child of the cannot_start test"
  ```

  (With the `Co-Authored-By` trailer from Global Constraints.)

### Task 2: Measure the stability and the mutations

**Files:**

- No file in the repository changes. Scripts and logs stay in `$S`.

**Interfaces:**

- Consumes: the committed `harden.rs` of Task 1; `/out/orig`, `loop.py`, `load.sh`, `delay2.so`.
- Produces: a table of results for the PR body: for each step and each Rust version, the number of
  runs, the number of failures, and the duration that `loop.py` prints.

Do each step in both containers. Do not run two load loops at the same time on the host.

- [ ] **Step 1: Build `/out/new`** from the Task 1 state in each container (see Environment).
  Confirm with `docker exec -u t $c sh -c 'cmp /out/new /out/orig; echo $?'` that the files differ.

- [ ] **Step 2: Set `--timeout 0` in `$S/load.sh`** (spec appendix text).

- [ ] **Step 3: Control run of the old code**

  Run: `docker exec -u t $c sh /s/load.sh /out/orig 20000`
  Expected: one or more lines with `exit=-6` and "memory allocation of 608 bytes failed". If there
  is none, run it one more time. If there is still none, stop and report: the load no longer makes
  the race, and Step 4 proves nothing.

- [ ] **Step 4: Natural load, new code**

  Run: `docker exec -u t $c sh /s/load.sh /out/new 20000`
  Expected: one result line only: `20000  exit=127  helikon sandbox init: cannot start the command:
  execve: No such file or directory (os error 2)`.

- [ ] **Step 5: Window held open, free chunks used**

  Run: `docker exec -u t -e LD_PRELOAD=/out/delay2.so -e DRAIN=1 -e DELAY_US=5000 -e EXIT_US=30000
  $c python3 /s/loop.py /out/new 500 4 cannot_start_works_without_memory`
  Expected: `500  exit=127` with the one good line.

- [ ] **Step 6: Fork while the main thread allocates**

  Run: `docker exec -u t -e LD_PRELOAD=/out/delay2.so -e DRAIN=1 $c python3 /s/loop.py /out/new
  5000 16 cannot_start_works_without_memory`
  Expected: `5000  exit=127` with the one good line. A `TIMEOUT` or an `exit=99` is a failure:
  stop and report it with the stderr text.

- [ ] **Step 7: Mutations (in the tree copy only, never in the worktree)**

  For each of these five lines, put it as the first statement of `cannot_start` in the tree copy,
  build, and run the complete test 200 times. Restore the copy from the worktree after each one.

  ```rust
  let _ = std::hint::black_box(format!("{what}"));
  let _ = std::hint::black_box(error.to_string());
  let _ = std::hint::black_box(Vec::<u8>::with_capacity(50));
  let _ = std::hint::black_box(Vec::<u8>::with_capacity(100));
  let _ = std::hint::black_box(Vec::<u8>::with_capacity(600));
  ```

  Run the complete test (the outer process, not the child command), 200 times:
  `docker exec -u t $c sh -c 'f=0; for i in $(seq 200); do /out/mut --exact
  exec::ns::init::harden::tests::cannot_start_works_without_memory >/dev/null 2>&1 || f=$((f+1));
  done; echo failed=$f'`
  Expected for each mutation: `failed=200`.

  Also run the same 200-run command with `/out/new`. Expected: `failed=0`.

  Baseline for the 50-byte mutation: build `harden.orig.rs` plus the `with_capacity(50)` line, and
  run it 200 times. Record the result. This is information for the PR, not a pass criterion.
  Result: the old test failed 200 of 200 runs on each Rust version.

- [ ] **Step 8: Confirm that the worktree is clean**

  Run: `git status --short` in the worktree. Expected: no output.

- [ ] **Step 9: Report** the table of results. Give the exact output lines of `loop.py` for Steps
  3 to 6. Mark each value as observed. Do not give a result that you did not see.
