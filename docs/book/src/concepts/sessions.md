# Sessions

A session models conversation persistence as an **append-only event log**, not
a flat message list. The log shape buys deterministic replay for evals, an audit
trail for regulated deployments, and event-sourcing-style durability — at the
cost of a projection step before a provider can read it.

## The `Session` trait

`Session` lives in `paigasus-helikon-core` (re-exported as
`paigasus_helikon::core::Session`). It is an `async_trait` with three methods:

```rust
#[async_trait]
pub trait Session: Send + Sync {
    async fn append(&self, events: &[SessionEvent]) -> Result<(), SessionError>;
    async fn events(&self, since: Option<SequenceId>) -> Result<Vec<SessionEvent>, SessionError>;
    async fn snapshot(&self) -> Result<ConversationSnapshot, SessionError>;
}
```

- `append` writes events to the end of the log.
- `events` reads the log; `since` is **exclusive** — `Some(SequenceId(n))`
  returns events strictly after position `n`, `None` returns the whole log.
- `snapshot` returns a `ConversationSnapshot` — the canonical
  `messages: Vec<Item>` view that providers consume. Every shipped backend
  (`MemorySession`, SQLite, PostgreSQL and Redis) implements it as `project` over `events(None)`.

A `SequenceId(pub u64)` is a monotonic position in one log. `SessionError` is a
`#[non_exhaustive]` enum with `Unavailable`, a type-erased
`Backend(Box<dyn Error + Send + Sync>)` variant, and an `Other(anyhow::Error)`
escape hatch. Backends wrap their own error type with the
`SessionError::backend(e)` helper.

## The event log

Each entry is a `SessionEvent` — a `#[non_exhaustive]`, serde-tagged enum
(`#[serde(tag = "type", rename_all = "snake_case")]`). Every variant carries a
`ts: jiff::Timestamp` recording when it was logged:

| Variant | Carries |
| --- | --- |
| `UserMessage` | `content: Vec<ContentPart>` |
| `AssistantMessage` | `content: Vec<ContentPart>`, `agent: String` |
| `ToolCalled` | `call_id`, `name`, `args: serde_json::Value` |
| `ToolReturned` | `call_id`, `content: Vec<ContentPart>` |
| `HandoffOccurred` | `from: String`, `to: String` |
| `Compacted` | `summary: String`, `original_count: u64` |
| `ToolDeferred` | `deferral_id`, `call_id`, `name`, `args: serde_json::Value`, `prompt`, `handoff_path: Vec<String>` |

Constructor helpers stamp `ts = Timestamp::now()` for you:
`SessionEvent::user_message(content)`,
`SessionEvent::assistant_message(content, agent)`,
`SessionEvent::tool_called(call_id, name, args)`,
`SessionEvent::tool_returned(call_id, content)`,
`SessionEvent::handoff_occurred(from, to)`, and
`SessionEvent::compacted(summary, original_count)`. The `tool_deferred` event comes from `SessionEvent::tool_deferred(&pending)`, which takes a `PendingToolCall`.

### Projection

`project(events: &[SessionEvent]) -> ConversationSnapshot` folds the log into a
message list. Most variants map one-to-one to an `Item`; `HandoffOccurred` and
`ToolDeferred` are audit-only and yield no message; `Compacted` drops the `original_count`
preceding events' messages and emits the summary as an `Item::System`.

`project()` also repairs a session that was stored before the handoff transfer
result was emitted directly after the handoff. In such a log, the result of a
transfer call comes late, after the child events. `project()` moves that result
to directly after the transfer calls. It replaces the synthetic cancel text with
the transfer text. The repair moves a late transfer result only when both the
transfer call and its result are still in the projected history. If compaction
removed the transfer call, the result stays where it is and keeps its text.
The stored log does not change. Every built-in session
backend builds its snapshot with `project()`, so its snapshot has the repair.

**Provider caveat:** a `Compacted` summary renders as `Item::System`. Some
provider translators move system messages to a top-level field. For Anthropic,
Bedrock and Gemini, the summary reaches the model as a top-level instruction,
not as a positional cutover. OpenAI and LiteLLM keep each system message at its
position. See [Compaction](#compaction) below for the details.

### Open deferrals

A `ToolDeferred` event is open when no `ToolReturned` event with the same
`call_id` follows it in the log. `open_deferrals(events)` returns the open calls
in log order, with the raw arguments from the event. While a deferral is open,
the log holds a `ToolCall` with no `ToolResult`, so `snapshot()` is not valid
provider input. See [Deferred tool calls](./permissions-guardrails-hooks.md#deferred-tool-calls).

The `args` field holds the raw effective arguments, not redacted. A secret in
the arguments persists in the session store.

**Rollback note.** Once a host stores a `tool_deferred` event, it cannot roll back
below this version, because an older reader cannot parse the row. Enable deferral
only after every reader of the session store runs this version.

## Shipped backends

### `MemorySession` (in core)

`MemorySession` is an in-memory backend backed by a `Mutex<Vec<SessionEvent>>`,
re-exported as `paigasus_helikon::core::MemorySession`. One instance is one
session — there is no `session_id`. It is the right default for tests and
ephemeral runs:

```rust
use std::sync::Arc;
use paigasus_helikon::core::MemorySession;

let session = Arc::new(MemorySession::new());
```

### `SqliteSession` (`paigasus-helikon-sessions-sqlite`)

For persistent or multi-session storage, the `sessions-sqlite` feature pulls in
`paigasus-helikon-sessions-sqlite` (re-exported as
`paigasus_helikon::sessions_sqlite`). `SqliteSession` stores logs in a single
SQLite database; many sessions share one `sqlx::SqlitePool` and are isolated by
`session_id`. The constructors are `async` and return
`Result<_, SessionError>`:

```rust
use std::sync::Arc;
use paigasus_helikon::sessions_sqlite::SqliteSession;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
};
use std::time::Duration;

let opts = SqliteConnectOptions::new()
    .filename("sessions.db")
    .create_if_missing(true)
    .journal_mode(SqliteJournalMode::Wal)
    .synchronous(SqliteSynchronous::Normal)
    .busy_timeout(Duration::from_secs(30));
let pool = SqlitePoolOptions::new().connect_with(opts).await?;

// `open` runs embedded migrations as a side effect, then opens the session.
let session = Arc::new(SqliteSession::open(pool, "user-42").await?);
```

`SqliteSession::open` runs the embedded migrations on every call (one
round-trip). When you manage many sessions against an already-migrated pool,
call `SqliteSession::migrate(&pool).await?` once at startup, then use
`SqliteSession::open_without_migrate(pool, session_id)` (synchronous, no
`Result`) on the hot path. `SqliteSession::session_id()` returns the id the
instance reads and writes.

Appends serialize through SQLite's database-level write lock (`BEGIN IMMEDIATE`
plus a `(session_id, sequence)` primary key), so the backend is safe for
concurrent writers. `synchronous = NORMAL` is the recommended pairing with WAL
for multi-writer workloads (durability-for-throughput trade: a power loss may
drop the newest commits, never corrupt). `busy_timeout` caps how long one
append waits for the write lock — under sustained contention the worst-placed
writer waits out the entire backlog ahead of it, so size the timeout against
`writers × appends × worst-case transaction latency`, not a single
transaction. An append that exhausts it fails cleanly with
`SessionError::Backend` ("database is locked"), persisting nothing; the
session stays usable.

### `PostgresSession` (`paigasus-helikon-sessions-postgres`)

For durable, production-grade storage, the `sessions-postgres` feature pulls in
`paigasus-helikon-sessions-postgres` (re-exported as
`paigasus_helikon::sessions_postgres`). `PostgresSession` stores each session's
event log in a `session_events` table with a `JSONB` payload column. Many
sessions share one `sqlx::PgPool` and are isolated by `session_id`. The
constructors are `async` and return `Result<_, SessionError>`:

```rust,ignore
use std::sync::Arc;
use paigasus_helikon::sessions_postgres::PostgresSession;

let pool = sqlx::PgPool::connect("postgres://user:pass@localhost/mydb").await?;

// Migrate once at process start (idempotent; serialized by advisory lock).
PostgresSession::migrate(&pool).await?;

// Hot path: skip the _sqlx_migrations round-trip.
let session = Arc::new(PostgresSession::open_without_migrate(pool, "user-42"));
```

`PostgresSession::open` runs migrations and opens the session in one call.
`PostgresSession::migrate(&pool)` + `open_without_migrate(pool, id)` separates
the one-time migration from the per-session constructor for high-throughput paths.
`PostgresSession::session_id()` returns the id the instance reads and writes.

Concurrent writers are serialized per-session via `pg_advisory_xact_lock` —
each `append` takes an advisory lock keyed on `hashtextextended(session_id, 0)`
inside a single transaction, then computes `COALESCE(MAX(sequence), -1) + 1` to
allocate contiguous sequence numbers; the lock auto-releases at `COMMIT`. Because
`hashtextextended` produces a **64-bit** key, the full advisory-lock key space is
used and writers to different sessions effectively never collide — distinct from
the 32-bit `hashtext`, which could occasionally serialize unrelated sessions.

**TLS:** the crate's `sqlx` dependency uses `tls-rustls-aws-lc-rs`, matching the
workspace-wide `CryptoProvider`. A ring-backed TLS variant would cause a
dual-`CryptoProvider` panic under `cargo test --workspace --all-features` and is
intentionally absent.

### `RedisSession` (`paigasus-helikon-sessions-redis`)

For low-latency shared storage, the `sessions-redis` feature pulls in
`paigasus-helikon-sessions-redis` (re-exported as
`paigasus_helikon::sessions_redis`). `RedisSession` stores each session's events
in a Redis Stream at key `helikon:session:{id}:events`. Each entry carries `seq`
(monotonic integer), `kind` (variant tag), `payload` (JSON), and `ts`
(nanoseconds since Unix epoch).

```rust,ignore
use std::sync::Arc;
use paigasus_helikon::sessions_redis::RedisSession;

// Convenience constructor — plaintext connection.
let session = Arc::new(RedisSession::connect("redis://127.0.0.1/", "user-42").await?);
```

For TLS or custom retry behaviour, supply a pre-built `ConnectionManager`:

```rust,ignore
use paigasus_helikon::sessions_redis::RedisSession;

let client = redis::Client::open("rediss://user:pass@redis.example.com:6380/")?;
let conn   = redis::aio::ConnectionManager::new(client).await?;
let session = Arc::new(RedisSession::new(conn, "user-42"));
```

Each `append` call runs an atomic Lua script that reserves the next sequence
numbers from a per-session counter (`INCRBY` on `helikon:session:{id}:seq`) and
issues one `XADD` per event. Because Redis executes Lua atomically (single-threaded
command loop), two concurrent callers can never produce the same sequence number
or leave gaps. Sourcing `seq` from a monotonic counter rather than `XLEN` keeps
sequence numbers unique even if the stream is later trimmed.

**TLS:** the crate's `redis` dependency enables no rustls feature. Ring-backed
rustls features in `redis` would register a second `CryptoProvider` and
reproduce the dual-provider panic under `--all-features`. TLS is therefore
**BYO-connection**: build a TLS-configured `ConnectionManager` with the
workspace's aws-lc-rs provider and pass it to `RedisSession::new`.

**Operational note:** `RedisSession` never calls `XADD … MAXLEN` or `XTRIM`, so
the stream grows unboundedly. The per-session sequence counter keeps `seq` values
monotonic and unique even across a trim, but trimming still **drops the trimmed
events from history** (`events()` reads the stream itself). Run the session
keyspace under `maxmemory-policy noeviction` — a key-eviction policy that silently
dropped stream entries (or the counter key) would lose event data. Use
`CompactingSession<RedisSession>` to bound growth within the event log.

## Compaction

Long-running conversations accumulate events; the growing projected context
eventually exceeds the provider's context window. `CompactingSession<S>` (in
`paigasus-helikon-core`, re-exported as
`paigasus_helikon::core::CompactingSession`) is a transparent wrapper over any
`Session` that fires automatic LLM-based summarisation when a token-count
estimate exceeds a configurable threshold.

### Token counting

`TokenCounter` is a pluggable trait:

```rust
pub trait TokenCounter: Send + Sync {
    fn count(&self, items: &[Item]) -> usize;
}
```

The default implementation is `HeuristicTokenCounter` —
`ceil(total_chars / 4)`, where `total_chars` is the count of Unicode scalar
values (`str::chars().count()`) across every `ContentPart::Text` and
`ContentPart::Reasoning` field, recursing into nested `ToolResult` content, and
also counting `Item::System` running-summary text (necessary so the
post-compaction count is measured correctly). `Item::ToolCall` name and args
(compact JSON) also contribute, as does `ContentPart::ToolUse` `.name` + `.args`
(the equivalent nested-in-content form emitted by Anthropic-style providers).
Image and audio source parts contribute zero. `ContentPart::ProviderData` counts the length of its serialized `data`, because Gemini bills thought signatures as input tokens. Anthropic thinking blocks and Bedrock reasoning blocks also add tokens: the next request sends them back, and Anthropic counts them as input. The estimate counts the stored provider data before translation. The translator can omit a thinking block, and the API can drop or strip a sent block. So the estimate can be higher than the billed input, and compaction can start earlier. The estimate is high for some models. It is much too high for Bedrock redacted blocks: 34 blocks cost about 140 billed tokens, and the estimate counts about 4,000. The estimate is also much higher than the reasoning tokens of the OpenAI Responses API: the default counter counts the full stored layout. In a recorded response, the entry of one reasoning item has 3,136 characters for 12 reasoning tokens. In these cases, set a higher threshold or use your own `TokenCounter`.
The heuristic is deterministic and dependency-free. Swap it with a
model-specific tokenizer by passing a custom `impl TokenCounter` to the builder.

### Building a `CompactingSession`

```rust
use std::sync::Arc;
use paigasus_helikon::core::{CompactingSession, MemorySession};

let session = CompactingSession::builder(MemorySession::new(), model)
    .threshold(4096)   // fire compaction when estimated tokens exceed this
    .build()?;
```

`builder` accepts any `S: Session` by value and any `Arc<dyn Model>`. Optional
setters: `.token_counter(Arc<dyn TokenCounter>)`, `.model_settings(...)`, and
`.prompt(String)` to override the built-in summarisation instruction. The
builder rejects `threshold == 0`.

### How compaction fires

On every `append`:

1. The new events' character estimate is added to a running cheap counter.
2. When the cheap estimate suggests the threshold may be exceeded, the wrapper
   reads the inner session, projects it with `project`, and calls
   `TokenCounter::count` for the authoritative figure.
3. If `tokens > threshold`, the wrapper sends the current projected messages
   plus a trailing `UserMessage(prompt)` to the model, collects the
   `TokenDelta` stream into a summary string. If the summary is
   whitespace-only the result is logged at `warn!` and skipped — no
   `Compacted` marker is appended. Otherwise
   `SessionEvent::Compacted { summary, original_count }` is appended to the
   inner session.
4. While a deferred tool call is open, the wrapper skips compaction and logs a
   `debug!` message. A summary would hide the `ToolCall` that the resume needs. The
   compaction runs again after the host resolves the call.
5. The user's events are always persisted first. Model/summary-generation
   failures are logged at `warn!` and swallowed, but inner-session read/write
   failures during compaction (reading the log, or appending the `Compacted`
   marker) still propagate out of `append`.

The cheap running counter is **initialised to `usize::MAX`**, so the very first
`append` to a freshly constructed wrapper always runs the authoritative read.
This is what makes resume correct: a `CompactingSession` wrapping an
already-populated durable backend (the typical Postgres or Redis use-case)
compacts the existing backlog on the first append, rather than silently treating
the session as empty.

### Compaction model: full-history running summary

`CompactingSession` maintains a **full-history running summary**. When the
projection reaches a `Compacted` marker it drops every message that preceded the
marker and emits the summary as a single `Item::System`. A later compaction does
the same against the messages that accumulated after the previous marker, so the
conversation is always represented as one `System` summary followed by the most
recent events.

A **keep-recent-window** mode (summarise an older prefix while keeping the last
*K* turns verbatim) is explicitly out of scope — it requires changes to
`project()` and is deferred to a future ticket.

**Convergence.** Compaction lowers the projected count below `threshold` only
when the model's summary is itself shorter than `threshold`. If the summary is
still over threshold, a guard prevents an infinite loop: compaction is skipped
when the projected snapshot is empty (`messages.is_empty()`) or when its sole
message is already an `Item::System` running summary — a lone `System` has
nothing useful to collapse and re-compacting it would loop forever. Two operational
constraints documented on the type: set `threshold` comfortably below the
summarisation model's context window (the wrapper sends the full projected
history in the summarisation call), and choose a model that reliably produces
summaries materially shorter than `threshold`.

**Provider caveat.** The compaction summary projects to `Item::System` (see
[Projection](#projection) above). Provider translators handle
system messages in different ways. Anthropic joins them with newlines into the
top-level `system` field. Bedrock moves each one into the `system` slot as a
separate text block. Gemini collects their text parts into `systemInstruction`.
With these three, the summary reaches the model as a top-level instruction, not
as a positional cutover in the message stream. OpenAI and LiteLLM keep each
system message as a `system` role message at its position in the history.

**Concurrency.** `CompactingSession` assumes a **single logical writer per
session** — the normal runner model where one run owns the session and appends
serially. The inner backend remains fully durable and concurrency-safe; the
compaction bookkeeping is not atomic against a concurrent append through the
same wrapper. Concurrent writers should share the same *inner* backend directly,
not a single wrapper instance.

## Backend conformance

Every shipped `Session` backend passes the same conformance suite from the
`paigasus-helikon-sessions-testkit` crate:

| Test | What it verifies |
| --- | --- |
| `run_append_read` | Events written by `append` are returned by `events` in order |
| `run_watermark_exclusive` | `events(Some(SequenceId(n)))` returns only positions strictly after `n` |
| `run_projection` | `snapshot()` equals `project(&events(None))` |
| `run_concurrent_writers` | 16 concurrent tasks × 10 appends each — every event present exactly once |
| `run_tool_deferred` | A log with deferred tool calls: every field comes back unchanged, `snapshot()` adds no item for a deferral, `open_deferrals` finds the open deferrals, and a watermark inside an `append` batch reads correctly |

`MemorySession`, `SqliteSession`, `PostgresSession`, and `RedisSession` all run
`run_all`. Adding a new backend means passing this suite before it ships.
The testkit also runs `run_tool_deferred` against
`CompactingSession<MemorySession>` with `threshold(1)`. This proves that the
wrapper stores deferrals exactly and does not compact over an open deferral.

### Run the suite against your own backend

The testkit is a normal library crate. Add it as a dev-dependency and call
`run_all` with a factory that returns a fresh, empty session for each call.
`run_all` needs a Tokio runtime, and a `multi_thread` runtime with
`worker_threads = 4` is recommended. See the
[testkit README](https://crates.io/crates/paigasus-helikon-sessions-testkit) for the full steps.

## Plugging a session into a run

`RunContext` accepts any `Arc<dyn Session>` via the `.with_session(...)` setter.
The quickest path is `RunContext::ephemeral(())`, which already installs an
in-memory `MemorySession`. To substitute a persistent backend, call
`.with_session(...)` on the ephemeral context:

```rust
use std::sync::Arc;
use paigasus_helikon::core::{MemorySession, RunContext};

// Default: in-memory session.
let ctx: RunContext<()> = RunContext::ephemeral(());

// Persistent: swap the session backend.
// let ctx: RunContext<()> = RunContext::ephemeral(())
//     .with_session(Arc::new(SqliteSession::open(pool, "user-42").await?));
```

Any `Session` impl drops in via `.with_session(Arc::new(your_backend))`. Swap
`MemorySession` for `SqliteSession::open(pool, "user-42").await?` to persist
across process restarts. Tools do **not** see the session handle — persistence is
the runner's job, not a tool's.

## Run-lifecycle persistence

Loading prior history and writing new events is wired by the **runner**, not by
the agent loop. `TokioRunner` (the `runtime-tokio` feature) does it around each
run:

- **Before the run**, it calls `session.snapshot()`, prepends those messages to
  the run's `AgentInput`, and seeds a `SessionRecorder` with the new turn. A read
  failure is a hard error — the run cannot faithfully resume from an unreadable
  session.
  The runner builds the seed with `seed_conversation`. A `System` item and a
  user message with only blank text are not turn items. When the new input has
  no turn item, the runner adds the user message "Continue." if the last turn
  item is an assistant message, or if no turn item exists. The session does not
  store the added message.
- **During the run**, the recorder observes the agent's `AgentEvent` stream,
  accumulating assistant messages, tool calls/results, and handoffs as
  `SessionEvent`s.
- **After the run**, it drains the recorder and calls `session.append(...)`.
  Persistence here is best-effort: an append error is logged via `tracing` and
  never propagated, so the run's outcome is unaffected. `drain` also synthesizes
  a `ToolReturned` for any tool call interrupted mid-flight, so the log
  projects to a provider-valid conversation. A deferred call is the exception.
  It gets no synthetic `ToolReturned`, because it waits for a host decision.
  Until the host resolves it, the snapshot is not valid provider input (see
  [Open deferrals](#open-deferrals)).

**Strict write for deferred calls.** Two cases are not best-effort. A run that
ends with `RunDeferred`, and a run that resumes deferred calls, must not lose
the write. If the append fails, `TokioRunner` returns `RunError::SessionWrite`.
For `run_streamed`, the stream ends with `RunFailed` and `collect` returns the
same error. `SessionWrite` does not prove that the session stored nothing. For
example, `CompactingSession` stores the events and then can fail on the
compaction. Before it recovers, the host must read the session to see its state.
The host must keep one writer for each session. See
[Deferred tool calls](./permissions-guardrails-hooks.md#deferred-tool-calls).

**Rollback note.** Once a host stores a `tool_deferred` event, it cannot roll back
below this version, because an older reader cannot parse the row. Enable deferral
only after every reader of the session store runs this version.

Running an `Agent` directly (without a runner) executes against the session in
the `RunContext` but performs no automatic load-or-persist — that lifecycle
belongs to the runner. See [Agent loop](./agent-loop.md) and
[Multi-agent patterns](./multi-agent-patterns.md) for how runs are driven.
