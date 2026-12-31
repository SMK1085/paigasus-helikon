# SMA-1147: make `cannot_start_works_without_memory` stable

Date: 2026-12-31. Status: approved 2026-12-31, and updated with the results of the implementation.

## Intent

The unit test `exec::ns::init::harden::tests::cannot_start_works_without_memory` in
`paigasus-helikon-tools` failed one time on the required check `test (ubuntu-latest, stable)`. The
failure blocked a release PR. The test must be stable, and it must keep its value: it must fail if
`cannot_start` needs an allocation.

## Cause (measured)

The cause was reproduced in a Linux container (linux/arm64, Debian glibc 2.41). The runs used Rust
1.95.0 and 1.101.0, selected with `RUSTUP_TOOLCHAIN`, as uid 1500 with no capabilities.

- `run_again` starts the test binary again with `--exact --nocapture`. libtest always runs the test
  on a new thread. The libtest main thread continues after it starts that thread.
- After the start, the main thread allocates. The calls are `running_tests.insert` and
  `timeout_queue.push_back` in `test::run_tests` (`library/test/src/lib.rs`, lines 448 and 449 in
  1.95.0). The `push_back` grows a `VecDeque<TimeoutEntry>` and asks for 608 bytes.
- The test thread sets `RLIMIT_AS` to 1 byte and uses all memory that `malloc` can still give. If
  the main thread is late, its 608-byte allocation fails. The allocation error handler of Rust then
  aborts the process with SIGABRT.
- Six core files from natural failures show the same two stacks. Thread 1 (libtest main) is in
  `abort` below `VecDeque::push_back`. Thread 2 (the test) is in `write` below `say` below
  `cannot_start`.
- The natural failure rate was 14 to 60 in 20000 runs. It needed heavy load (stress-ng with CPU,
  context switch and memory workers, two CPUs, 64 parallel runs). No failure occurred in 20000
  runs with CPU load only.

The product code is not the cause. `apply_child_limits`, `say` and `exit` call no allocator.
`cannot_start` has one indirect call: glibc `strerror_r` calls `malloc(20)` for its message
catalog. That call gets NULL, glibc continues, and the output is correct. It cannot abort the
process.

## Goals

1. The limited process has one thread only, so no other thread can allocate after the limit.
2. The test still fails each time if `cannot_start` makes an allocation that Rust must satisfy,
   for each size up to 1 MiB. The test of today does not guarantee this for all sizes (see "The
   memory drain").
3. The reason for the design is in the code, so a later change does not remove it.
4. The doc comment of `cannot_start` is exact about the glibc call.

## Non-goals

- No change to the behaviour of product code.
- No change to the five other tests that use `run_again` (see "The other tests").
- No committed stress script or CI job for the loop. The appendix has the scripts and commands.
- No helper function for the fork. One test uses it.
- No test on musl. The workspace has no musl target in CI.

## Anti-goals

- A correction that only makes the race less probable.
- A correction that depends on the internal structure of libtest, std or the glibc allocator.

## Approaches

### A. `run_again` passes `--test-threads=1` (rejected)

This is the first proposal in the ticket. libtest still starts a thread for the test with this
flag, in 1.95.0, 1.99.0 and 1.100.0. The main thread still allocates four times after the start
(48 or 64 bytes, 48 bytes, and two `calloc` calls in `recv`). These calls usually get memory from
free chunks of the allocator, so the test passed 60000 natural runs. With the race window held
open and the free chunks used, it failed 500 of 500 runs. This is an anti-goal: it only makes the
race less probable, and it depends on libtest and glibc internals.

### B. `fork()` in the child, limit only the forked process (selected)

The child branch of the test forks. `fork` copies only the thread that calls it, so the new
process has one thread. That process sets the limit, uses all memory and calls `cannot_start`. The
middle process waits and exits with the same code. Results: 0 failures in 60000 natural runs on
each Rust version, and 0 in 500 runs with the window held open and the free chunks used. The
mutations `format!("{what}")` and `error.to_string()` in `cannot_start` each failed 500 of 500
runs.

Trade-off: POSIX does not make `malloc` safe after `fork` in a process that has more than one
thread. glibc makes its allocator usable in the child of a fork. The test code is Linux-only and
CI uses glibc. No run hung. This approach depends on that behaviour of glibc, not on the
structure of its allocator. A time limit in the forked process changes a possible deadlock
into a fast failure (see "Design").

### C. A child without the test harness (rejected)

A `harness = false` test target has no libtest thread. The crate already has one such target,
`os_sandbox_ns`. But `cannot_start` and `apply_child_limits` are `pub(super)` in a private module,
so this approach needs a test-only path to private functions. A run through the complete sandbox
cannot use up the free chunks of the allocator before `cannot_start`. It costs more than B and
gives no more safety.

### D. `Command::pre_exec` in the outer test (rejected)

The outer test could do the limit, the drain and `cannot_start` in a `pre_exec` closure. That
needs no second start of the test binary and no middle process. But the outer process runs many
tests on many threads. One of them can hold a glibc lock, for example for the message catalog, at
the moment of the fork. `strerror_r` in the child can then block. In the process that `run_again`
starts, the only other thread is the libtest main thread.

## Design

All changes are in `crates/paigasus-helikon-tools/src/exec/ns/init/harden.rs`.

### The test `cannot_start_works_without_memory`

In the branch for `CHILD`:

1. Call `libc::fork()`. A result below 0 is a test failure: panic with the OS error.
2. In the forked process (result 0):
   1. Call `libc::alarm(30)`. If the process blocks, for example on an allocator lock, SIGALRM ends
      it, and the test fails fast. Without this, a deadlock holds the CI job, which has no time
      limit of its own.
   2. Do the steps that the branch does today, in the same order: `apply_child_limits` with
      `address_space_bytes: Some(1)`, then the memory drain (see below), then
      `cannot_start("execve", ENOENT)`.

   This process must not return to the harness. The last call is `cannot_start`, which has the
   type `!`. Put no statement after it in that block.
3. In the middle process, call the existing `super::super::wait_for(pid)`. Then:
   - If the forked process exited, `exit` with its exit code.
   - Otherwise write the raw wait status to stderr and `exit(99)`. The middle process has no
     limit, so it can format the text. The outer assertion on stderr then shows the status. The
     codes 0, 101 (libtest), 125 (`FAILED`) and 127 (`CANNOT_START`) have other meanings.
   - An error from `wait_for` is a panic.

The middle process uses `exit` (`libc::_exit`), as the other child branches do. The forked process
inherits stderr, so the outer process captures the line that `cannot_start` writes.

The outer part of the test does not change: it asserts the exit code `CANNOT_START` (127) and the
exact stderr text.

A comment in the branch gives the reason for the fork: libtest runs the test on a second thread,
and its main thread allocates after it starts the test. The comment names no libtest line number.

### The memory drain

The loop of today asks `malloc` only for powers of two, from `1 << 20` down to `1 << 3`. The glibc
cache of each thread (tcache) has one list for each chunk size in steps of 16 bytes, up to 1040
bytes. `malloc` does not split a chunk from that cache for a smaller request. So a free chunk of,
for example, 64 bytes can stay available, and a 50-byte allocation in `cannot_start` can then
succeed. The test of today has this gap too.

The measurement did not show this gap. The test of today, with a 50-byte allocation added to
`cannot_start`, failed 200 of 200 runs on each Rust version. So the gap depends on which chunks
the cache of the test thread has at that moment. The sizes in 16-byte steps remove that dependency.

Use one loop over two ranges of sizes. First the powers of two from `1 << 20` down to `1 << 11`,
as today. Then each multiple of 16 from 1040 down to 16, which replaces the small powers of two
and empties each list of the cache. For each size, call `malloc` until it gives NULL.

### The helper `run_again`

Add one sentence to its doc comment: the child has the libtest main thread too, so a child branch
that removes a resource which that thread needs must fork first.

### The doc comment of `cannot_start`

Today: "This allocates nothing, because a limit can stop every allocation." New text, in substance:
it needs no allocation. glibc `strerror_r` can try a small `malloc` for its message catalog, and it
continues when that fails. No code changes.

### What stays for the builder

The exact comment text, and the form of the wait status in the message.

## The other tests

Each of the five other `run_again` tests was examined on Rust 1.95.0 and 1.101.0. After libtest
starts the test thread, `strace` shows only `rt_sigprocmask`, `gettid` and a futex wait on the main
thread. Each test passed 300 of 300 runs with the race window held open.

| Test | Race | Reason |
|---|---|---|
| `child_limits_apply` | No | The main thread opens no fd. `1 << 40` bytes of address space is sufficient. |
| `a_lower_process_limit_of_the_worker_stays` | No | The main thread starts no thread and no process. |
| `child_nofile_is_soft_and_hard` | No | The main thread opens no fd. |
| `child_nofile_is_capped_by_the_hard_limit` | No | The main thread opens no fd. |
| `a_limit_that_fails_exits_with_127` | No | The main thread writes no file. Stdout is a pipe. |

This is an accepted risk, not a proof. A failure in one of these tests needs a libtest main thread
that opens an fd, starts a thread or a process, or writes a file after it starts the test. libtest
does none of these today. A fork in each of the five tests would add code for a failure that
cannot occur now. The new sentence on `run_again` records the rule for a later change.

## Verification

The `ns` module is Linux-only. The macOS host does not compile the change, so all checks of the
code run in a Linux container. The appendix has the setup, the scripts and the commands.

1. On the host: `cargo fmt --all -- --check`.
2. In the container, on Rust 1.95.0 and on the newest stable. Each run sets `RUSTUP_TOOLCHAIN` and
   prints `rustc --version`, because `rust-toolchain.toml` selects `stable`. Each run uses a uid
   that is not 0, because two of the six tests return early for root.
   1. `cargo clippy -p paigasus-helikon-tools --all-features --all-targets -- -D warnings`.
   2. `cargo test -p paigasus-helikon-tools --all-features --lib harden`: the six `run_again`
      tests pass.
   3. Control: the child command of the code before the change fails one time or more in 20000
      runs under the load. This shows that the load still makes the race.
   4. The child command of the new code passes 20000 runs under the same load. The load must run
      for the full loop.
   5. The child command passes 500 runs with the race window held open and the free chunks of the
      main thread used (`DELAY_US`, `EXIT_US`, `DRAIN`).
   6. The child command passes 5000 runs with `DRAIN` and without `DELAY_US`. The main thread then
      calls `malloc` many times while the test thread forks. A result `TIMEOUT`, or an exit code
      99, is a failure.
   7. Mutations, not committed. The complete test fails 200 of 200 runs with each of these lines
      at the start of `cannot_start`: `format!("{what}")`, `error.to_string()`, and
      `Vec::<u8>::with_capacity(n)` for `n` = 50, 100 and 600. Each value goes through
      `std::hint::black_box`.
3. CI: the legs `test (ubuntu-latest, stable)` and `test (ubuntu-latest, 1.95)` show that the test
   works on x86_64 and on the Ubuntu glibc. One green run does not show stability there. The
   stability on x86_64 follows from the structure: the limited process has one thread.

## Limits of the evidence

- The reproduction ran on linux/arm64 with Debian glibc. It did not run on x86_64 or on the CI
  runner. The same size (608 bytes) and the same message make the same cause very probable.
- It is not known how often a natural run forks while the main thread is in `malloc`. Step 2.6 of
  the verification is the specified check for this case.
- It is not recorded how long each loop of 20000 runs took. The load of the investigation stopped
  after 300 s, so the last runs of a loop possibly had no load. The new commands remove this limit.
- The Rust version of the failed CI run is not known.
- The libtest source of 1.101.0 was not read. Its core files show the same stacks.
- That glibc makes `malloc` usable after `fork` comes from knowledge of glibc, not from a reading
  of its source for this work.

## Release and documentation

The change is test code and one doc comment on a `pub(super)` function. It needs no hand-made
version bump, no mdBook edit and no README edit. Commit type: `test(tools)`.

## Acceptance criteria of the ticket

| Criterion | Where it is met |
|---|---|
| The thread that makes the failed allocation is known. | "Cause (measured)": the libtest main thread. |
| The test passes in a loop of many runs on Linux, also under CPU load. | Verification, steps 2.3 to 2.6. |
| The test still fails if `cannot_start` allocates memory. | "The memory drain" and Verification, step 2.7. |
| The other tests that use `run_again` are checked for the same race. | "The other tests". |

## Appendix: scripts and commands for the loops

These files are not committed. Make them again from this text.

Image, one for each Rust version (`BASE` is `rust:1.95` or the newest `rust:1`):

```dockerfile
ARG BASE
FROM ${BASE}
RUN apt-get update -qq && apt-get install -y -qq gdb stress-ng strace util-linux python3 >/dev/null
RUN useradd -m -u 1500 t && mkdir -p /target /out && chown t /target /out \
    && chmod -R a+rwX /usr/local/cargo /usr/local/rustup
USER t
```

Container: mount a copy of the tree at `/src` and the scripts at `/s`. Set
`CARGO_TARGET_DIR=/target` and `RUSTUP_TOOLCHAIN=<exact version>`. Build with
`cargo test -p paigasus-helikon-tools --all-features --lib --no-run`, and copy the test binary to
`/out/<name>`. The child command is the test binary with `--exact --nocapture
exec::ns::init::harden::tests::cannot_start_works_without_memory` and
`HELIKON_TEST_CHILD_LIMITS=1`.

`loop.py BIN N PAR TEST [libtest arguments]` runs the child command N times, PAR at a time, and
counts each pair of exit code and stderr:

```python
#!/usr/bin/env python3
import os, subprocess, sys, collections, concurrent.futures as cf, re, time
b, n, par, test, extra = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4], sys.argv[5:]
env = dict(os.environ, HELIKON_TEST_CHILD_LIMITS="1")
args = [b, "--exact", "--nocapture", *extra, "exec::ns::init::harden::tests::" + test]
def one(_):
    try:
        p = subprocess.run(args, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
    except subprocess.TimeoutExpired:
        return ("TIMEOUT", "")
    e = p.stderr.decode(errors="replace").strip().splitlines()
    return (p.returncode, re.sub(r"thread '.*' \(\d+\)", "thread X", " | ".join(e))[:230])
t = time.time()
with cf.ThreadPoolExecutor(par) as ex:
    c = collections.Counter(ex.map(one, range(n)))
print(f"N={n} par={par} extra={extra} test={test} {time.time()-t:.1f}s")
for k, v in c.most_common(12): print(f"  {v:6d}  exit={k[0]}  {k[1]}")
```

`load.sh BIN N` is the load that made the natural failure. The load has no time limit, and the
script stops it after the loop:

```sh
#!/bin/sh
bin=$1; n=$2; shift 2
stress-ng --quiet --cpu 8 --switch 16 --vm 4 --vm-bytes 256M --timeout 0 &
s=$!; sleep 1
taskset -c 0,1 python3 /s/loop.py $bin $n 64 cannot_start_works_without_memory "$@"
kill $s; wait
```

`delay.c` holds the race window open. Build it with `cc -shared -fPIC -o /out/delay.so delay.c
-ldl`, and load it with `LD_PRELOAD`:

```c
#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdlib.h>
#include <unistd.h>
#include <sys/syscall.h>
/* The thread that makes a thread sleeps after pthread_create. This changes no logic. */
int pthread_create(pthread_t *t, const pthread_attr_t *a, void *(*f)(void *), void *x) {
  int (*real)(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *) =
      dlsym(RTLD_NEXT, "pthread_create");
  int rc = real(t, a, f, x);
  const char *d = getenv("DELAY_US");
  if (d) usleep(atoi(d));
  /* DRAIN: that thread takes the free chunks of its own cache (at most 4096 of each size). */
  if (getenv("DRAIN"))
    for (size_t z = 1024; z >= 16; z -= 16)
      for (int i = 0; i < 4096; i++) { void *volatile q = malloc(z); if (!q) break; }
  return rc;
}
/* Hold the process open at _exit, so that the other thread runs in the final state. */
void _exit(int code) {
  const char *d = getenv("EXIT_US");
  if (d) usleep(atoi(d));
  for (;;) syscall(SYS_exit_group, code);
}
```

Commands, in the container as uid 1500:

```sh
sh /s/load.sh /out/orig 20000                      # step 2.3, must show failures
sh /s/load.sh /out/new 20000                       # step 2.4
LD_PRELOAD=/out/delay.so DRAIN=1 DELAY_US=5000 EXIT_US=30000 \
  python3 /s/loop.py /out/new 500 4 cannot_start_works_without_memory    # step 2.5
LD_PRELOAD=/out/delay.so DRAIN=1 \
  python3 /s/loop.py /out/new 5000 16 cannot_start_works_without_memory  # step 2.6
```

A good run of the child command has the exit code 127 and one line on stderr.
