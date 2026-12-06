# SMA-893: no raw SSE payload in the log on a parse failure (OpenAI)

Linear: [SMA-893](https://linear.app/smaschek/issue/SMA-893). Related: SMA-892
(PR #438, section "Known limitation" of
`docs/superpowers/specs/2026-12-05-sma-892-responses-stream-terminal-guard-design.md`),
SMA-896 (unknown Responses event type), SMA-894 (cancel check in the Responses
loop), SMA-895 (conformance scenario), SMA-897 (filed during this spec: the
crate does not compile with async-openai's `middleware` feature).

Status: approved. Sven approved every recommended answer at Gate 1
(2026-12-06). The decisions:

1. Approach 2 (own SSE transport). Decided by Sven at Gate 1 (2026-12-06).
2. Remove the hidden 3x retry of async-openai (ADR-10). The docs point to
   `RetryingModel`. Decided by Sven at Gate 1 (2026-12-06).
3. Mark the change as breaking (a minor bump on 0.x), with a CHANGELOG
   upgrade note. Decided by Sven at Gate 1 (2026-12-06).
4. One upstream issue at `64bit/async-openai` about the ERROR log, after the
   PR is open, with no private data. Decided by Sven at Gate 1 (2026-12-06).
5. A Linear follow-up for Chat `{"error": {...}}` in the stream: map it to an
   API error type. Not in this change. Decided by Sven at Gate 1
   (2026-12-06).

## Intent

async-openai 0.43.0 parses each SSE event with `serde_json::from_str::<O>`
(`stream` in its `client.rs`). On a parse failure it calls
`map_deserialization_error` (`error.rs`):

```rust
let json_content = String::from_utf8_lossy(bytes);
tracing::error!("failed deserialization of: {}", json_content);
```

So every SSE event that does not parse gives one ERROR line with the full raw
event. The raw event can contain model output. The crates in this workspace
do not log raw payloads. The line also appears for a turn that completes:
since SMA-892, the Responses loop drops a parse error after `Finish`, but
async-openai has already written the line.

`paigasus-helikon-providers-openai` cannot stop the line today. The parse and
the log happen inside async-openai, before the error reaches our stream loop.
On non-wasm targets they happen in a task that async-openai starts with
`tokio::spawn`.

A probe (a temporary lib test on `main` at `ce36661`, removed after the run)
confirmed this on 2026-12-05. It used wiremock, `test_tracing::start()` and the
default current-thread `#[tokio::test]`:

- Chat, a chunk with `"created": "SMA893_SENTINEL"`: the capture had one event
  on target `async_openai::error` with
  `message=failed deserialization of: {..."created":"SMA893_SENTINEL"...}`.
  The stream item was
  `Err(Other(malformed openai response: invalid type: string "SMA893_SENTINEL", expected u32 at line 1 column 70))`.
  So the `ModelError` text also quotes the value.
- Responses, an event with an unknown `type` and a sentinel field: the same
  ERROR line with the full event. The `ModelError` text quoted the unknown
  type and listed all 60 known variant names.

So a test can see the line (red first), and the error text leak is real.

Upstream `main` of async-openai has the same code (checked 2026-12-05). No
upstream issue asks for a change. async-openai 0.43.0 is the newest release.

### Two classes of parse failure

The border is whether `serde_json::from_str::<serde_json::Value>` accepts the
`data:` field. The approaches below differ on exactly this border.

- **Class A: the data parses to `Value`, but not to the typed event.**
  Examples: a Responses event `type` that async-openai does not know
  (SMA-896); a missing required field or a value of the wrong JSON type
  (schema drift); an OpenAI-compatible server (`base_url`) that sends a Chat
  chunk without `created`, or an `{"error": {...}}` object in the Chat stream.
- **Class B: the data does not parse to `Value`.** Examples: non-JSON data
  from a proxy; a string with a lone UTF-16 surrogate escape (`"\ud83d"`),
  for example if a server splits one emoji over two text deltas; a raw control
  character inside a string. `serde_json` rejects the last two when it builds
  a `String` (`read.rs`, `LoneLeadingSurrogateInHexEscape`). The last two can
  carry model text. A connection cut does not make Class B:
  `eventsource-stream` 0.2.3 drops an event that has no terminating blank line
  when the body ends (`EventStream::poll_next`), so a half-written event is
  never parsed.

Note: the typed parse of today does not check a string that it skips (a field
the type does not model, such as `obfuscation` in the captured Responses
fixtures). A `Value` parse checks every string. So a `Value` parse is
stricter, and an event that parses today can become Class B under a design
that parses to `Value` first.

## Goals

- **Acceptance criterion 1, in full:** for every SSE event of the Chat and
  Responses streams that does not parse (Class A and Class B), before and
  after the terminal event, no log line contains the raw event or a field
  value of it. This holds for the recommended approach (Approach 2). The
  fallback approach (Approach 1) meets it only for Class A; see "Approaches".
- The `ModelError` text for a parse failure contains no field value of the
  event. One named exception: the Responses event `type`, only if it matches
  `^[a-z0-9_.]{1,64}$`. Otherwise the text says `invalid`.
- The stream behaviour for a parse failure does not change:
  - Chat: the stream yields `Err` and ends, as today. The Chat backend sends
    `Finish` only at the end of the body (`chat.rs`, the `None` arm), so a bad
    chunk after the `finish_reason` chunk or the usage chunk also fails the
    turn. That is today's behaviour, and SMA-891 made it a non-goal.
  - Responses before the terminal event: `Err`, then the end, as today. After
    the terminal event: the SMA-892 gate drops it, as today. SMA-896 can then
    change the unknown-type case to "skip".
- The error text keeps enough information to find a schema drift: the path of
  the field that failed (for example `choices[0].delta.created`), with no
  values. A map key is shown only if it matches the field-name pattern
  `^[a-z_][a-z0-9_]{0,63}$` (see "Path rendering" below).
- Tests show each point for both backends (acceptance criterion 2).

## Non-goals

- No change to the SMA-896 behaviour (skip an unknown Responses event type).
  This change gives SMA-896 a typed failure to match on.
- No change to `paigasus-helikon-core`, the agent loop or other providers.
  Only `paigasus-helikon-providers-openai` uses async-openai.
- No fix for SMA-897 (the `middleware` feature). It is a separate ticket.
- No global or scoped `tracing` filter set by this crate (see Approach 5).

## Anti-goals

- No raw payload in a log line or an error text that this crate makes. This
  includes debug lines. A debug line may record: the event type (with the
  pattern rule above), the failure kind, the field path, and the length of
  the `data:` field in bytes.
- A complete turn must not lose its `Finish`, its `Usage` or its tool calls.
- An error before the terminal event must not disappear.
- The HTTP request must stay byte-equal in its method, path, query, headers
  and JSON body to what async-openai sends today.

## Approaches

1. **Read the stream as `serde_json::Value` through async-openai `byot`.**
   Enable the `byot` feature, call `create_stream_byot::<_, Value>`, and parse
   to the typed events in this crate. SMA-896 proposes the same mechanism.
   - It fixes Class A only. Class B data does not parse to `Value`, so
     async-openai still logs it at ERROR, and a `Value` parse makes Class B
     wider (see the note above). Acceptance criterion 1 would need an
     amendment.
   - Cost 1 (feature unification): Cargo turns `byot` on for every crate in
     the build that uses async-openai 0.43. With it, 11 typed methods skip a
     `#[cfg(not(feature = "byot"))]` block. In 7 of them the block sets the
     stream flag (`chat().create_stream`, `completions().create_stream`, two
     image methods, `audio().speech()` and `transcriptions()` stream methods,
     `responses().create_stream`). A user who calls one of them directly then
     gets one JSON body. `eventsource-stream` finds no event in it, so the
     user's stream gives zero items and no error. Also, after we ship `byot`,
     downstream crates can call `*_byot` without their own feature, so a later
     removal breaks their build.
   - Cost 2: the Responses backend sets no `stream` field. It relies on the
     typed `create_stream`. With `byot` that method no longer sets it. This is
     also a latent bug today: a user crate that turns on `byot` (or `full`)
     makes our Responses request go out without `stream`, and the turn ends
     empty with no error. Approach 2 removes the bug too.
2. **Own SSE transport in this crate (decided by Sven at Gate 1, 2026-12-06).** Send the
   request with `reqwest`, read the body with `eventsource-stream`, and parse
   each event in this crate. Keep async-openai for the request and event
   types and for `OpenAIConfig` (URL, headers, query, through the public
   `Config` trait).
   - It fixes Class A and Class B. async-openai never sees the SSE body, so
     `map_deserialization_error` is never called on the stream paths. It also
     never sees the error body, so its `read_error_response` logs (a non-JSON
     4xx body at ERROR, a 5xx body at WARN) go away for this crate.
   - No `byot`, so no Cost 1. It sets `stream: true` itself, so no Cost 2.
   - It gives SMA-896 the `Value` read site for free.
   - Retry change: async-openai puts `OpenAIRetryLayer::default()` on every
     request (`executor.rs`, `ReqwestExecutor::new`). It retries 429, 5xx and
     connect errors up to 3 times, with no log in our crate. The crate docs
     (`src/error.rs`, lines 4-10) say that, per ADR-10, retries belong to
     `RetryingModel` and the loop does not retry silently. Approach 2 has no
     hidden retry, so it follows ADR-10. But it is a behaviour change: a 429
     now reaches the caller on the first attempt. Users who do not wrap the
     model in `RetryingModel` see more `RateLimited` and `Unavailable` errors.
     (Accept it and document it: decided by Sven at Gate 1, 2026-12-06.)
   - Costs: a larger diff (one transport module, the builder and the model
     struct). The crate must copy the status mapping of
     `read_error_response`. Two dependencies become direct:
     `eventsource-stream` and `serde_path_to_error`. Both are already in
     `Cargo.lock`, so `deny` sees no new crate. Wire-parity risk is covered by
     tests.
3. **Upstream fix in async-openai.** Ask upstream to log at `debug` level, or
   to log the error and the length without the payload. This fixes everything
   with no code here, but the timing is not in our control. With Approach 2 it
   is not needed for this crate. It is still good for other async-openai
   users. One upstream issue, after the PR is open: decided by Sven at Gate 1
   (2026-12-06).
4. **Docs only** (`async_openai::error=off`). Does not meet the acceptance
   criteria. Rejected.
5. **A `tracing` filter set by this crate.** Rejected: a library must not
   replace its user's subscriber, and the async-openai parse task does not see
   a thread-local default subscriber.

**Recommendation: Approach 2.** It is the only approach in this crate that
meets acceptance criterion 1 in full. It has no feature-unification side
effect, it fixes the Cost 2 latent bug, and it removes a hidden retry that
ADR-10 forbids. It is larger than Approach 1, but the extra code is one
transport module with tests. If Sven rejects the retry change, or prefers the
smaller change, Approach 1 is the fallback. Then acceptance criterion 1 must
be amended to Class A, and a Linear follow-up must track Class B.

## Design (Approach 2)

### Model and builder

- `OpenAiModel` replaces `client: Client<OpenAIConfig>` with
  `http: reqwest::Client` and `config: OpenAIConfig`. Both are `Debug`;
  `OpenAIConfig` keeps the key in a `SecretString`, which `Debug` redacts.
- `OpenAiModelBuilder::build` keeps the user's `http_client`, or uses
  `reqwest::Client::new()`. That is what `async_openai::Client::with_config`
  uses today. No public API change.

### Transport module (new, `src/backend/transport.rs`)

```rust
/// POST `body` to `path` and return the SSE `data:` fields, one per event.
pub(crate) async fn post_sse<B: Serialize>(
    model: &OpenAiModel,
    path: &str,
    body: &B,
) -> Result<BoxStream<'static, Result<String, ModelError>>, ModelError>
```

- Request: `model.http.post(model.config.url(path))`,
  `.query(&model.config.query())`, `.headers(model.config.headers())`,
  `.json(body)`. This is the same as async-openai's `build_request_parts` for
  `OpenAIConfig`. The builder confirms the header set against async-openai's
  `client.rs` and records it in a test.
- Status not 2xx: read the body as bytes and build the same
  `OpenAIError::ApiError(ApiErrorResponse { .. })` that `read_error_response`
  builds, then call the existing `map_openai_error`:
  - 5xx: message = the body as lossy UTF-8, other fields `None`.
  - Other: parse `async_openai::error::WrappedError`. If the parse fails, map
    to `ModelError::Other` with the text `malformed openai error response
    (status {status}, {len} bytes)`. Today async-openai gives
    `JSONDeserialize` here and logs the body at ERROR.
  - No log line with the body.
- Body: `response.bytes_stream().eventsource()`. For each event:
  - `data == "[DONE]"`: end the stream (Chat sends it; async-openai ends on
    it).
  - `event == "keepalive"`: skip it (async-openai skips it).
  - Otherwise yield `Ok(data)`.
  - An `eventsource-stream` error or a `reqwest` error: yield
    `Err(ModelError::Transport(..))` and end. The text is the error's
    `Display`, as today (`StreamError` and `Reqwest` map to `Transport`).
- The stream is pulled by the consumer. There is no spawned task and no
  unbounded read-ahead channel. Cancellation stays in the backend loops.

### Event parse helper (new, in the same module or `backend/event.rs`)

```rust
pub(crate) enum ParseFailure {
    /// `data` is not JSON (Class B).
    NotJson { len: usize },
    /// Responses only: `type` is not a known event type.
    UnknownType { event_type: SafeType, len: usize },
    /// The event has the wrong shape (Class A).
    BadShape { event_type: Option<SafeType>, path: String, len: usize },
}

pub(crate) fn parse_event<T: DeserializeOwned>(data: &str) -> Result<T, ParseFailure>
```

- Parse `data` to `Value` first. On failure: `NotJson`.
- Read `type` from the `Value` before the typed parse. `SafeType` holds the
  string only if it matches `^[a-z0-9_.]{1,64}$`; otherwise it holds
  `invalid`.
- Typed parse with `serde_path_to_error::deserialize(&value)` (by reference,
  so `value` stays readable). On failure, keep only the path. Drop the inner
  serde message: it can quote values.
- Path rendering (decided in the plan, recorded here after review):
  serde_path_to_error reports a struct field and a map key with the same
  segment kind, so the renderer cannot tell them apart. A segment is shown
  only if it matches `^[a-z_][a-z0-9_]{0,63}$`; otherwise it is `{}`. Thus a
  payload map key that matches this pattern can appear in the error text.
  The limit is the pattern: at most 64 lowercase ASCII characters, digits and
  `_`. No Chat or Responses event type that this crate parses has a map
  field today, so only a future map-typed field can expose a key.
- `UnknownType` vs `BadShape`: the Responses wrapper checks the `type`
  against the variant names first (for example with a `Deserialize` of only
  the `type` field into a field-less tag enum, or a match on the path result;
  the builder picks). This is what SMA-896 matches on.
- Implementation finding (Task 1, 2026-12-06): `ResponseStreamEvent` is an
  internally tagged enum (`#[serde(tag = "type")]`). serde buffers the
  content before it dispatches on the tag, so `serde_path_to_error` gives
  the root path for every error inside it. The tests showed this. Two rules
  follow:
  - `UnknownType` vs `BadShape` does not use the path. The helper probes
    `T` with `{"type": <raw type>}` only. If that probe error starts with
    `unknown variant`, the type is unknown. Otherwise the type is known and
    the failure is `BadShape`. No serde text is stored.
  - The `BadShape` path for a root-path error comes from a bounded field
    probe (`locate_field`): a "missing field `x`" error names `x`; else the
    helper removes one top-level key at a time (at most 64 keys) and keeps
    the key whose removal changes the error. Every key goes through the
    field-name rule. If no key is found, the path is `.`. So the path is
    exact for Chat chunks and one level deep for Responses events.
- For SMA-896: `event_type` is `Some(SafeType)` only when `type` is a JSON
  string. A missing `type` and a non-string `type` both give `None`. A
  string `type` that fails the `SafeType` pattern gives `SafeType` with the
  value `invalid`. `NotJson` stays a separate variant.
- `ParseFailure` has a `Display` that renders only its own fields, and a
  method `to_model_error() -> ModelError::Other`. The text prefix is fixed:
  `malformed openai stream event:`.
- Each backend logs a failure at `debug` level on its existing target
  (`paigasus::openai::chat`, `paigasus::openai::responses`), with only the
  `ParseFailure` fields.

### Chat backend (`backend/chat.rs`, `invoke`)

- `post_sse(model, "/chat/completions", &body)` replaces
  `client.chat().create_stream(body)`. `build_request` already sets
  `stream: Some(true)` and `stream_options.include_usage`.
- `Some(Ok(data))`: `parse_event::<CreateChatCompletionStreamResponse>`.
  `Ok(chunk)`: `translator.consume(chunk)`, as today. `Err(f)`: debug log,
  `yield Err(f.to_model_error()); return;`.
- `Some(Err(e))`: `yield Err(e); return;`, as today.

### Responses backend (`backend/responses.rs`, `invoke` and `build_request`)

- `build_request` sets `stream: Some(true)`. The module doc that says
  async-openai sets it changes.
- `post_sse(model, "/responses", &body)` replaces `create_stream`.
- `Some(Ok(data))`: `parse_event::<ResponseStreamEvent>`. `Ok(event)`:
  `translator.consume(event)`, as today. `Err(f)`: debug log, then
  `translator.gate_stream_error(f.to_model_error(), source)` with `source` =
  `not_json`, `unknown_type` or `bad_shape`. This keeps the SMA-892 behaviour.
- `Some(Err(e))`: `gate_stream_error(e, "transport")`.
- `openai_error_source` goes away if nothing else uses it.

### Unchanged

- `map_openai_error` keeps its arms (`ApiError` is still built). Its
  `JSONDeserialize` arm becomes unused by the stream paths; it stays for
  exhaustiveness (see SMA-897).
- The cancellation arms and the SMA-892 gate.
- The request and event types from async-openai.

### Docs

- `crates/paigasus-helikon-providers-openai/README.md`: a short section
  "Errors, retries and logging": the crate does not retry; wrap the model in
  `RetryingModel` for retries (ADR-10). The crate logs no raw payload.
- `docs/book/src/concepts/model-providers.md`, OpenAI section: one sentence on
  the same retry rule. This is a user-visible behaviour change, so the book
  edit is in scope (decided, not left to the builder).
- Version: a breaking change (a minor bump on 0.x), with an upgrade note in
  the CHANGELOG, because the retry behaviour changes. Decided by Sven at
  Gate 1 (2026-12-06). The release mechanics follow
  `docs/runbooks/release-ascend.md`, "A breaking change in a crate with
  dependents".

## Tests

Every new log test must fail on the current code before the fix (red first).
The failing run must show the async-openai ERROR line with the sentinel.

### Capture rules

- The tests are lib tests (`src/test_tracing.rs` is `pub(crate)`), on the
  default current-thread `#[tokio::test]`, and call `test_tracing::start()`
  first. A code comment says why the flavor matters: the capture buffer is
  thread-local, and on today's code async-openai parses in a spawned task.
- **Canary:** each log test first runs
  `tokio::spawn(async { tracing::warn!(target: "sma893_canary", "canary") }).await`
  and checks that `captured()` holds it. This proves that a spawned task's
  WARN line reaches this test's buffer. Without it, a later runtime change can
  make every negative check pass for the wrong reason.
- **Sentinel:** each bad event carries a unique sentinel such as
  `SMA893_SENTINEL_<case>`. No captured WARN-or-above event, on any target,
  may contain it. The `Display` text of each `Err` item must not contain it.
- **Positive check:** each `Err` text starts with the new fixed prefix
  `malformed openai stream event:`. The old text started with
  `malformed openai response:`, so this check shows which path made the
  error.
- **Debug rule:** `ParseFailure` is built by a pure function. Unit tests
  check that its `Display` and its fields hold no sentinel, for every case
  below. The log call takes only those fields. (`test_tracing` records only
  WARN and above, by design, so the debug line itself is not captured.)

### Cases (wiremock)

Chat:

1. A text chunk, then a chunk with `"created": "SMA893_SENTINEL_c1"`. Expect
   `TokenDelta`, one `Err` with the path `created`, then the end.
2. A text chunk, then `{"error": {"message": "SMA893_SENTINEL_c2"}}`. Expect
   `Err`, the end, no sentinel.
3. A text chunk, the `finish_reason` chunk, the usage chunk, then the bad
   chunk of case 1. Expect `Err` (today's behaviour), no sentinel.
4. Class B: a text chunk, then
   `data: {"choices":[{"index":0,"delta":{"content":"SMA893_SENTINEL_c4 \ud83d"}}]}`
   (lone surrogate). Expect `Err` with kind `NotJson`, no sentinel.
5. Class B: `data: SMA893_SENTINEL_c5 not json`. Same expectation.

Responses:

6. Before the terminal event: `response.created`, then an unknown type
   `{"type":"response.sma893_unknown","x":"SMA893_SENTINEL_r6"}`. Expect one
   `Err` with `unknown_type` and the type name, no sentinel, and no list of
   variant names.
7. Before the terminal event: a `response.output_text.delta` with
   `"delta": 7` and `"item_id": "SMA893_SENTINEL_r7"`. Expect `Err` with the
   path `delta`.
8. After the terminal event: a text turn through `response.completed`, then
   the bad delta of case 7. Expect `Finish` last, no `Err`, no sentinel.
9. After the terminal event: the unknown type of case 6. Same expectation.
   This case holds after SMA-896 too.
10. Class B after the terminal event: a lone-surrogate delta. Same
    expectation.

Transport parity (new or existing `tests/*_wire.rs`):

11. Both backends: the request has method `POST`, path `/chat/completions` or
    `/responses`, `Authorization: Bearer <key>`, the `OpenAI-Organization`
    and `OpenAI-Project` headers when set, `Content-Type: application/json`,
    and `"stream": true` in the body. Red step for `stream`: write the
    Responses check first, move the call to `post_sse` without the
    `build_request` change, and see the check fail. A unit test on
    `build_request` output checks `stream` too.
12. Error mapping: 401 JSON error → `Refused`; 429 → `RateLimited`; 503 →
    `Unavailable`; 400 with a non-JSON body that holds a sentinel →
    `Other`, no sentinel in the log or the text.
13. No hidden retry: a 429 mock (a rate-limit body, not
    `insufficient_quota`, which async-openai does not retry) with
    `.expect(1)`. Today async-openai sends up to 4 requests with exponential
    backoff (`middleware/retry/openai.rs`), so this test is red first.
14. `[DONE]` ends the Chat stream; a `keepalive` event is skipped.

The existing streaming, cancellation and transport-error tests
(`tests/chat_streaming.rs`, `tests/responses_streaming.rs`,
`tests/cancellation.rs`, `tests/responses_transport_error.rs`) must pass with
no change. They are the regression net for the transport swap.

Fixture rules: hand-made protocol-violation fixtures get a provenance header
per `CONTRIBUTING.md` → "Wire-format fixtures". `.gitattributes` already pins
`crates/paigasus-helikon-providers-openai/tests/fixtures/*.txt` to LF. Inline
payloads in lib tests get a provenance doc comment.

No test asserts the async-openai ERROR line itself (except in the red run).
Such a test would turn red when upstream fixes the line.

## Relation to the sibling tickets

- **SMA-896** proposes `byot` + `Value` for the Responses backend. With
  Approach 2 it needs no `byot`: it matches `ParseFailure::UnknownType` in the
  Responses loop and skips the event. SMA-896 alone does not cover the Chat
  backend, Class B, the error text rule or the `stream` gap.
- **SMA-894** edits the `invoke` loop of `backend/responses.rs` (cancel check
  between yields). This change edits the same function: the call that makes
  the stream and the `Some(Ok)` and `Some(Err)` arms. The two edits are in
  different lines but in one function, so they conflict in text, not in
  design.
- **SMA-895** edits `tests/provider-stream-conformance` only. No overlap.
- **Recommended build order: SMA-893 first, then SMA-896 on top, with
  SMA-894 before or after SMA-893.** SMA-893 makes the read site and the
  typed failure; SMA-896 then is one match arm and its tests. If SMA-896
  went first with `byot`, the `byot` cost would ship, and SMA-893 would
  remove it again. One combined SMA-893 + SMA-896 PR is also fine, if Sven
  prefers fewer releases. SMA-894 is small; merge it first if it is ready,
  and rebase this change on it.

## Left to the builder

- The exact debug log and error texts, inside the rules above.
- Where the transport and the parse helper live.
- How `UnknownType` is told apart from `BadShape`.
- The test and fixture names.
