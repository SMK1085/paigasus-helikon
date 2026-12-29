# SMA-1067: AG-UI interrupts and resume, implementation plan

**Goal:** a tool call that needs an approval ends the AG-UI run with the interrupt outcome, and a new run with `resume` continues it.
**Design:** approved in paigasus-core (design SMA-1038 part 1, section 17, and part 2, sections 6.4 and 6.6). The form is `approved-flag`, as the Strands adapter 1.2.0 sends it.
**Source of the wire rules:** <https://docs.ag-ui.com/spec/1.0/basic/patterns/interrupt-resume>, read on 2026-12-28.
**Paths:** `$A` is `crates/paigasus-helikon-runtime-agentcore`.

**Decisions**

- Core does not change. It has deferred tool calls (SMA-803): `RunDeferred`, the raw arguments in the session log, and a resume with a new permission check. This runtime now uses them.
- The developer turns interrupts on with `AgentCoreServerBuilder::agui_interrupts`. Without it, an approval stays a denial, because each client could approve its own calls.
- `InterruptStore` keeps the session log of the interrupted run. The key is the thread id, together with the `Principal` if the `AuthLayer` sets one. The default store is in memory, with a limit.
- `InterruptStore::claim` removes the entry atomically before the run starts. So an approval runs a tool at most one time, and a crash after the claim runs it zero times.
- The interrupt id is the random deferral id of core. It is not made from the tool call id, because models repeat those.
- A resume uses only the stored log. The server does not read the `messages` of the client for it.
- A refused resume is an HTTP error with a `code`, and the interrupt stays open. The codes are those of the Strands adapter.
- After the security review: a small record stays after an answer (`INTERRUPT_ALREADY_ANSWERED`). A cancellation of no open interrupt starts a normal run. A principal gets its open interrupts again. The stored run has its key, and the server compares it. The store has limits in bytes and for each principal.
- The claim and the run are in one detached task. A disconnect stops a resumed run only after its answered calls.
- After the keep time, an approval is refused. A denial still works, and a run with no `resume` drops the interrupt.
- `/ws` has no interrupts. `helikon.approval` stays, for clients that read it.

## Task 1: Store (`$A/src/agui/interrupt.rs`)

- [x] Trait, in-memory store, the check of the answers. Tests: limit, expiry, claim, each payload.

## Task 2: Wire (`$A/src/agui/types.rs`, `map.rs`)

- [x] `ResumeEntry`, the `code` of a refusal, the interrupt outcome, the ids of a resumed run. Schema test.

## Task 3: Run (`$A/src/agui/sse.rs`, `server.rs`)

- [x] Tests first (`$A/tests/agui_interrupts.rs`): approve, deny, unknown, expired, other thread, other principal, two resumes at the same time, several calls, changed arguments, lost store, and the comparison with the Strands fixture.

## Task 4: Example, docs, gates

- [x] Approval in `agui_server` and `agui_client.mjs`, run with the official `@ag-ui/client`.
- [x] README of the crate, book pages, crate docs. fmt, clippy, tests, docs, markdownlint, book check.
