# SMA-460: claim-check payload codec for `runtime-temporal`

- **Linear:** [SMA-460](https://linear.app/smaschek/issue/SMA-460)
- **Date:** 2027-01-01 (revised after the builder check and the spec challenge)
- **Crate:** `paigasus-helikon-runtime-temporal`
- **Follow-ups:** SMA-1166 (in-run compaction), SMA-1167 (S3 blob store)

## 1. Intent

A durable run stops making progress when one Temporal payload is too large.
Each `call_model` activity input holds the full conversation, so a run
reaches the payload limit after about 15 to 20 turns. One large tool result
also reaches it in one step. The SDK then fails the task with a retryable
`PayloadsTooLarge` failure. With the default retry policy the run retries
with no end. With a finite attempt limit, a tool result becomes a tool
error that the model sees.

This change adds a claim check. A large payload goes to a blob store, and
the Temporal history holds only a small reference.

## 2. Goals, non-goals, anti-goals

### Goals

1. A run with a payload above the Temporal limit completes with the correct
   data, when the claim check is installed on the client and on the
   workers.
2. The claim check is opt-in. Without it, each byte on the wire is the same
   as before.
3. A fleet can turn it on with no drain, in two deploy steps.
4. The crate ships a blob store trait, an in-memory store and a filesystem
   store.
5. A short failure of the blob store does not lose a run that completed.
6. The documents give the new limits, the failure behavior and the rollout
   steps.

### Non-goals

- **In-run compaction.** The conversation in one run still only grows. The
  bytes move from the history to the blob store; their number does not
  decrease. SMA-1166 has this work.
- **An S3 or GCS store.** SMA-1167 has the S3 store.
- **Deletion of blobs.** The codec never deletes. See section 5.8.
- **Encryption or compression.** Section 5.12 gives the correct order for a
  user who adds their own codec.
- **A change to the workflow, the driver or the activity envelopes.**
- **A cache of blobs in the worker.**

### Anti-goals

- A payload, or a part of it, in an error message or in a log line.
- A reference in the history that makes a store read a path outside its
  root.
- A blob that the codec accepts although its content changed.
- A blob that a correct lifetime rule deletes while a run still needs it.
- A store call that blocks a worker with no time limit.

## 3. Facts that the design uses

Each fact is from the source at the pinned versions (`temporalio-* 1.0.0`,
`temporalio-sdk-core 0.9.0`, `temporalio-protos 0.9.0`).

1. `ClientOptions::data_converter` is a `DataConverter`. It holds one
   `PayloadCodec` (`temporalio-common`, `data_converters.rs`).
2. The caller builds the `Client` and gives it to `TemporalRunner::new` and
   to `TemporalAgentWorkerBuilder::client`. This crate thus cannot install a
   codec. The caller must.
3. Where the SDK applies the codec:
   - The worker: each workflow activation, each workflow completion (this
     includes query results), each activity task, each activity completion
     (`temporalio-sdk`, `lib.rs`).
   - The client: the workflow input at start, the run result, the query
     input and the query result (`temporalio-client`, `lib.rs`,
     `workflow_handle.rs`).
   - The workflow code sees decoded payloads, and the codec does not affect
     determinism. But the worker runs the codec again for each payload during
     a replay.
4. The codec gets a `SerializationContextData`. It gives the kind
   (workflow, activity, none), but no workflow id and no run id. A blob key
   thus cannot contain them.
5. `PayloadCodec::encode` and `decode` return a `BoxFuture<'static, _>`.
   The codec can do async I/O.
6. Search attributes do not go through the codec
   (`payload_visitor.rs`, `should_encode`).
7. What the SDK does when the codec returns an error:

   | Where | SDK behavior |
   |---|---|
   | Decode of a workflow activation | The workflow task fails. The server tries it again with no limit. |
   | Encode of a workflow completion | The workflow task fails. The server tries it again with no limit. |
   | Decode of an activity task | The activity attempt fails with a **retryable** failure (`application_failure(msg, false)`; the second parameter is `non_retryable`). The failure has no type. The message contains the text of the error. |
   | Encode of an activity completion | The same. The activity body already ran, so a retry runs the tool or the model call again. |
   | Client: encode of the input | `start_workflow` returns an error. |
   | Client: decode of the result or of a query result | The call returns a payload conversion error. |

   Thus: the text of a codec error can go into the history, and only
   `maximum_attempts` limits the retries of an activity.
8. The SDK awaits the decode inside the workflow poll loop and inside the
   activity poll loop of a worker. Until a decode returns, that loop gives
   out no other task.
9. The crate already has this rule: an error that can reach the history
   contains no payload bytes (`activity_input.rs`, `decode_arg`).
10. `Payload` has the field `external_payloads`, a list of
    `ExternalPayloadDetails { size_bytes }`, for "externally stored
    payloads associated with this payload" (`message.proto`). The protos
    also have `ExternalStorageReference { driver_name, claim_data }`. The
    Rust SDK 1.0 has no storage driver API that uses it.
11. `runner` sorts a payload conversion error of the result as
    `Unreadable`, which ends the wait at once (`outage.rs`,
    `classify_result`). `live` sorts it as permanent, which stops the live
    events of the run.
12. `sha2`, `uuid`, `tokio` (with `fs`) and `prost` are workspace
    dependencies. `prost` is a dev-dependency of this crate today.

## 4. Approaches

| Approach | Result |
|---|---|
| **A. A `PayloadCodec` that the caller installs.** The crate ships the codec, a `BlobStore` trait and a helper that builds the `DataConverter`. | **Selected.** No change to the workflow or to the wire. It is the standard Temporal claim-check pattern. |
| B. Offload in the driver: an activity input holds a reference to the earlier conversation and only the new items. | Rejected for this ticket. It is the only approach that decreases the bytes. But workflow code cannot do blob I/O, so it needs new activities and a wire change that breaks replay. SMA-1166 can use it. |
| C. A switch on `TemporalRunnerConfig` and on the worker builder. | Not possible. See fact 2. |

Blob stores (Sven selected this on 2027-01-01): the trait, an in-memory
store and a filesystem store. The S3 store is a follow-up. Reason: no new
dependency, and the filesystem store permits a test with two store
instances and the local Temporal server.

Reference format: a private JSON body, plus the standard
`external_payloads` field (fact 10). `ExternalStorageReference` as the body
was rejected: no Rust SDK API reads it, so it gives no interoperability
now, and the body has a version field for a later change.

## 5. Design

### 5.1 Public API

A new public module `claim_check` in `paigasus-helikon-runtime-temporal`.

```rust
/// The key of a blob: the SHA-256 of its bytes, as 64 lowercase hex characters.
pub struct BlobKey(/* private */);
impl BlobKey {
    pub fn as_str(&self) -> &str;
}
impl std::str::FromStr for BlobKey { /* accepts only ^[0-9a-f]{64}$ */ }
impl std::fmt::Display for BlobKey { /* ... */ }

/// The `FromStr` error of `BlobKey`.
pub struct InvalidBlobKey;

#[non_exhaustive]
pub enum BlobStoreError {
    /// The store has no blob with this key.
    NotFound,
    /// Each other failure.
    Other(Box<dyn std::error::Error + Send + Sync>),
}

#[async_trait]
pub trait BlobStore: Send + Sync + 'static {
    /// Store `bytes` under `key`.
    ///
    /// Contract: after a success, the store holds exactly `bytes`, and the
    /// age of the blob is not more than the time since this call. An
    /// implementation must not skip the write because the key exists.
    async fn put(&self, key: &BlobKey, bytes: &[u8]) -> Result<(), BlobStoreError>;
    /// Return the bytes of `key`.
    async fn get(&self, key: &BlobKey) -> Result<Vec<u8>, BlobStoreError>;
}

pub struct MemoryBlobStore { /* ... */ }   // Default + new()

pub struct FsBlobStore { /* ... */ }
impl FsBlobStore {
    /// Fails if `root` is not a directory that exists.
    pub fn open(root: impl Into<PathBuf>) -> std::io::Result<Self>;
}

/// The error inside the `PayloadConversionError::EncodingError` that the codec returns.
pub struct ClaimCheckError { /* ... */ }
impl ClaimCheckError {
    /// `true` for a store error or a timeout of a store call, and for a `NotFound`
    /// answer to a write.
    /// `false` for a blob that a read does not find after the 3 attempts, for an
    /// integrity error and for a reference that cannot be parsed.
    pub fn is_transient(&self) -> bool;
}

pub struct ClaimCheckCodec { /* ... */ }
impl ClaimCheckCodec {
    /// Offload each payload with more than `DEFAULT_THRESHOLD_BYTES` of data.
    pub fn new(store: Arc<dyn BlobStore>) -> Self;
    /// Change the size above which a payload goes to the store.
    pub fn with_threshold(self, bytes: usize) -> Self;
    /// Change the time limit of one store call.
    pub fn with_attempt_timeout(self, timeout: Duration) -> Self;
    /// Read references, but never write one. For the first rollout step.
    pub fn read_only(self) -> Self;
    /// Write a small test blob and read it back. Also works in read-only mode.
    pub async fn verify_store(&self) -> Result<(), ClaimCheckError>;
    /// A `DataConverter` with the default converters and this codec.
    pub fn into_data_converter(self) -> DataConverter;
}
impl PayloadCodec for ClaimCheckCodec { /* ... */ }

pub const DEFAULT_THRESHOLD_BYTES: usize = 65_536;            // 64 KiB
pub const DEFAULT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);
```

Use:

```rust
let store = Arc::new(FsBlobStore::open("/mnt/helikon/blobs")?);
let codec = ClaimCheckCodec::new(store);
codec.verify_store().await?;
let options = ClientOptions::new("default")
    .data_converter(codec.into_data_converter())
    .build();
let client = Client::new(connection, options)?;
// Give `client` to TemporalRunner::new and to the worker builder, as before.
```

The root is a subdirectory inside the mount, not the mount point.

`BlobKey` has no public constructor other than `FromStr`. A store thus
never gets a key that is not 64 hex characters.

### 5.2 The reference payload

A reference is a `Payload` with:

- metadata `encoding` = `binary/helikon-claim-check`
- data = the JSON object `{"v":1,"key":"<64 hex>"}`
- `external_payloads` = one entry with `size_bytes` = the length of the
  blob

The blob is the protobuf encoding of the complete original `Payload`, with
its metadata. `key` is the SHA-256 of the blob. The decode does not read
`external_payloads`; it is for the server and for operators.

### 5.3 Encode

For each payload, in the given order and in sequence:

1. In read-only mode, return it with no change.
2. If `payload.data.len()` is not more than the threshold, return it with
   no change.
3. If the payload is already a reference, return it with no change.
4. Encode the payload to bytes, calculate the key, `put` the blob, and
   return the reference.

The output has the same number of payloads in the same order.

### 5.4 Decode

For each payload, in the given order and in sequence:

1. If the `encoding` is not `binary/helikon-claim-check`, return it with no
   change. Each mode does this, so a codec reads a history that has plain
   payloads and references.
2. Parse the reference. An unknown `v` is an error that gives the number.
3. `get` the blob.
4. Calculate the SHA-256 of the bytes. If it is not the key, return an
   integrity error. Do not decode the bytes.
5. Decode the bytes to the original `Payload` and return it.

### 5.5 Time limits and retries

- One store call has a time limit (default 2 s, `with_attempt_timeout`). A
  timeout counts as a store failure.
- `put` and `get` get up to 3 attempts, with a wait of 100 ms and then
  400 ms. `NotFound` also gets the 3 attempts, because a shared network
  mount can report a new file late.
- An integrity error and a parse error get no second attempt.
- The worst case for one payload with the defaults is 6.5 s. It is below
  the default workflow task timeout of 10 s.

Reasons:

- Fact 8: a store call with no time limit can stop a complete worker.
- Fact 7: a failed `put` of an activity result makes the server run the
  tool or the model call again. Three attempts in the codec are cheaper
  than that.

The hash of a blob runs on the task that calls the codec. SHA-256 of a few
megabytes takes some milliseconds. No `spawn_blocking`.

### 5.6 Errors

The codec returns `PayloadConversionError::EncodingError` with a
`ClaimCheckError` inside. Its message holds only these items: the operation
(`put`, `get`, `verify`, `parse`), the key if one is known, and a fixed
text. It never holds payload bytes, and it never holds the text of the
store error. The store error can hold a path or a URL, and the message can
go into the history (facts 7 and 9).

The codec writes the store error to `tracing` with the target
`paigasus::runtime_temporal::claim_check`, at `WARN` for an attempt that it
tries again and at `ERROR` for the last failed attempt.

`is_transient()` is `true` for an error or a timeout of a store call.
`NotFound` to a write counts as a store error, so it is transient.
`NotFound` to a read after the 3 attempts is not transient: the blob is
gone, or the process uses a different store. An integrity error and a
reference that cannot be parsed are not transient.

The message for a blob that is not in the store says that the usual cause
is a store lifetime shorter than the Temporal retention, or a process that
uses a different store.

### 5.7 The stores

**`MemoryBlobStore`.** A map behind a mutex. For tests and for one process.
Its documentation says that it does not work between two processes.

**`FsBlobStore`.**

- `open` fails if the root is not a directory that exists. The store never
  creates the root. This does not find each missing mount, because a mount
  point with no mount is usually an empty directory that exists. The
  documents advise a subdirectory inside the mount as the root, and
  `verify_store()` at start.
- Path of a blob: `<root>/<first 2 hex characters>/<64 hex characters>`.
  The store creates the 2-character directory when it is necessary.
- `put` always writes: a temporary file in the same directory (its name has
  a UUID), then sync of the file, then rename, then on unix sync of the
  2-character directory and then of the root. A reader thus never sees a
  part of a blob, and each `put` makes the blob new (the trait contract)
  and repairs a bad file.
- A `put` that is cut off (a timeout of the codec, or a crash) can leave a
  `.tmp-<uuid>` file in a 2-character directory. It is harmless. The
  operator's lifetime rule by age must also cover these files.
- If the rename fails and a file with the same bytes is there (this can
  occur on Windows while a reader has the file open), `put` sets the
  modification time of that file to now and returns a success.
- `get` of a key with no file returns `NotFound`.
- On unix, a directory that the store creates has the mode `0700` and a
  file has the mode `0600`. Each client and each worker must thus run as
  the same unix user.
- The store builds a path only from a `BlobKey`. A key is 64 hex
  characters, so a path cannot leave the root.
- Its documentation says that each client and each worker must see the
  same directory.

### 5.8 Blob lifetime

The codec never deletes a blob. Keys are content hashes, so two runs can
share one blob, and the codec cannot know the last reader. Equal payloads
do not always share one blob, because the protobuf encoding of the metadata
map has no fixed order. The documents thus promise no deduplication.

The operator sets a lifetime rule on the store, by the age of the blob.
Each `put` makes the blob new (section 5.1), so a blob that a later run
uses again does not keep its first age.

The rule must keep a blob longer than the Temporal retention of the
namespace plus the longest run. A run has no upper limit by default. The
documents thus tell the user to set `RunConfig::timeout` when they use the
claim check, and to use that value in the rule.

A deleted blob makes its run impossible to replay and its result
impossible to read.

A workflow reset makes a new run that uses references of the first run
again, with no new `put`. Those blobs keep their first age, but the new run
starts a new retention period. The documents tell an operator who resets
runs to add the age of a run at its reset to the rule.

### 5.9 Rollout and rollback

The two-step rollout is mandatory for a fleet that runs now.

1. Deploy each client and each worker with `ClaimCheckCodec::read_only()`,
   and call `verify_store()` at start. No reference exists yet. Each
   process can now read one. `verify_store()` proves that the process can
   write to and read from its own configured store. It does not prove that
   two processes use the same store.
2. Deploy each client and each worker without `read_only()`.

What occurs when a process without the codec gets a reference:

| Process without the codec | Result |
|---|---|
| A worker gets the workflow input | The workflow task fails and the server tries it again with no limit. The run waits for a worker with the codec. |
| A worker gets an activity input | The attempt fails with a retryable failure. The task waits for a worker with the codec, within `maximum_attempts`. |
| A workflow worker gets the result of `call_model` or `render_instructions` | The run ends as `AgentFailed`, with no retry. |
| A workflow worker gets the result of `invoke_tool` | The model gets a tool error for a tool call that succeeded, and the run continues. The model can call the tool again. |
| A client gets the run result | The runner cannot read the result. The run ends with `RunOutcomeUnknown` at once. |
| A client gets a live event page | The live events stop. The events arrive at the end of the run. |

Rollback:

1. Stop new runs.
2. Keep the codec in write mode until each run on the task queue has
   ended. A run with a large conversation cannot continue in read-only
   mode.
3. Change to `read_only()`.
4. Keep `read_only()` until the Temporal retention has passed. A closed
   run with references is not readable without the codec.

The threshold can change at any time. It changes only what a process
writes, and each process with the codec reads each reference.

### 5.10 Interaction with live events

The worker also encodes the result of the `live_events` query. A page can
hold up to 1 MiB, which is more than the threshold. A large page thus
becomes a blob that no history references. The documents say this. The
design does not change the page size, because a smaller page changes the
number of polls for each user, also without the claim check.

### 5.11 The runner and a store failure on the client

Fact 11: without a change, a short store failure on the client ends the
wait for the result, although the run completed.

Change `classify_result` in `outage.rs` and the sort of a query error in
`live.rs`: if the error has a `ClaimCheckError` with `is_transient()` in
its source chain, sort it as transient. The runner then tries again within
the outage limit that exists (5 minutes by default), as for a server
outage. Each other payload conversion error stays as it is now.

For the wait for the result, this store failure has its own kind (`Store`)
and its own clock, because a wait that fails slowly closes each outage. The
clock starts at the first store failure and stops at a failure of another
kind. The wait ends with `RunOutcomeUnknown` (limit reached) when the store
has failed for the outage limit. A limit of zero turns the recovery off.

The first step of this task is a check that the source chain of the client
error still has the `ClaimCheckError`. If the client error does not keep
it, the builder stops and reports, and does not invent a different
mechanism.

### 5.12 A user codec for encryption

`DataConverter` holds one codec. A user who also encrypts writes a codec
that calls the two in this order:

- encode: encrypt, then `ClaimCheckCodec::encode`
- decode: `ClaimCheckCodec::decode`, then decrypt

The blob is then encrypted. The other order stores the blob as plain text
and encrypts only the reference. The module documentation has this text
and an example.

## 6. New limits and behavior (for the documents)

With the claim check on:

- One payload is no longer limited by the Temporal payload limit.
- The history holds about 150 bytes for each offloaded payload. Payloads
  below the threshold stay in the history and still count for the total
  history limit of the server (50 MB by default).
- Each `call_model` input is still the full conversation. The blob store
  thus gets a number of bytes that grows with the square of the number of
  turns. A run of 50 turns with 50 KB for each turn writes about 64 MB.
  This is the number without a replay.
- A replay runs the codec again for the whole history: one `get` for each
  offloaded activity result and one full `put` for each offloaded activity
  input, in sequence, inside one workflow task. It must fit in the workflow
  task timeout (10 s by default; this crate does not set it). With about
  200 ms of store time for one turn, a run reaches 10 s at 50 turns. A task
  that times out is given out again and can time out again.
- The limits that stay are the context window of the model, the memory of
  the worker, and the gRPC message limit for the sum of the payloads in one
  workflow task.
- Each offloaded activity start on a worker waits for one `get`. The
  activity poll loop gives out the tasks in sequence, so a slow store
  limits the start rate of a worker.
- The Temporal Web UI shows the reference, not the content. To read the
  content, get the blob by its key.

Store failures:

- A short failure costs retries in the codec and no more.
- A longer failure while a tool result is encoded makes the server run the
  tool again. This is the same rule as "Tool idempotency under
  crash-retry".
- A blob that is gone or changed fails each read. The operator gets the
  error on the tracing target.
  - A failed decode of a workflow task is retried with no limit, whatever
    the retry policy.
  - An activity that cannot decode its input fails on each attempt. With the
    default retry policy it retries with no end, and the operator must
    terminate the run.
  - With a finite `maximum_attempts` the attempts run out. For `call_model`
    the run then ends as failed. For `invoke_tool` the model gets a tool
    error. `render_instructions` has no retry setting, so it always retries
    with no end.

## 7. Tests

Unit tests in the crate (no server):

- Round trip: a payload above the threshold becomes a reference and comes
  back equal, with its metadata. The reference has `external_payloads`
  with the blob size.
- A payload at the threshold stays; a payload one byte above goes to the
  store.
- `read_only()` writes nothing and still reads a reference that a writing
  codec made.
- Decode passes a plain payload in each mode.
- A mixed list keeps its order and its length.
- Integrity: a changed blob gives an error that is not transient, and no
  payload. The store gets 1 call.
- A missing blob gives the message of section 5.6, after 3 attempts.
- An unknown reference version gives an error with the number.
- Leak tests: for each error path, the message does not contain the payload
  data and does not contain the text of the store error. The payload data
  is a bare string, so the test cannot pass by accident.
- Retries: a store that fails two times and then succeeds gives a success;
  a store that always fails gives a transient error after 3 attempts.
- Time limit: a store that never returns gives a transient error, and the
  call ends (paused Tokio time).
- `verify_store` succeeds on a good store, also in read-only mode, and
  fails on a store that loses the blob.
- `BlobKey::from_str` rejects a wrong length, uppercase, a `/` and `..`.
- `FsBlobStore`:
  - `open` fails for a path that does not exist and for a file.
  - Round trip between two store instances on the same directory.
  - A second `put` is a success and makes the file newer.
  - A `put` over a file with wrong content repairs it.
  - `get` of a missing key is `NotFound`.
  - No temporary file stays after `put`; the file is below the root.
  - On unix, the modes are `0700` and `0600`.
- Runner: a result error with a transient `ClaimCheckError` is sorted as
  transient; one with a permanent `ClaimCheckError` and one with no
  `ClaimCheckError` stay `Unreadable`. The same for the live query sort.

Live tests in `tests/temporal_live.rs` (env-gated, as the others). The
harness gets a way to give a data converter to `connect()`. The client and
the worker use two `FsBlobStore` instances on one temporary directory.

- With the codec: a tool returns 3 MB. The run completes, the second model
  request holds the complete 3 MB result, and the directory holds at least
  one blob.
- Control, without the codec: the same run. The `invoke_tool` activity has
  the failure cause `PayloadsTooLarge` (or, with the finite attempt limit
  of the harness, the model gets the `tool activity failed:` text and not
  the 3 MB result). This proves that the first test measures the codec.

## 8. Documents

- Crate docs (`lib.rs`):
  - Replace "Payload Budget and Conversation Size" with the two cases
    (without and with the claim check), the limits and behavior of
    section 6, the rollout and rollback steps, and the blob lifetime rule.
    Correct the sentence that says that a large tool result fails its
    activity outright. Remove the sentence that names the claim check as
    follow-up work. Keep compaction as follow-up work, with SMA-1166.
  - "Tool idempotency under crash-retry": add the store failure case.
  - "Worker-Side Posture and Security Boundary": the blob store is a
    second persistence boundary with the same content as the history. The
    access rules of the namespace do not protect it, and the deletion of a
    workflow does not delete its blobs.
- `crates/paigasus-helikon-runtime-temporal/README.md`: a short section on
  the claim check.
- `docs/book/src/concepts/runtimes.md`: update the payload paragraph.
- `CHANGELOG.md` of the crate: an upgrade note under `## [Unreleased]` with
  the rollout steps.

The facade re-exports the complete crate as `runtime_temporal`, so the
facade needs no change.

## 9. Release

- The change adds public API and breaks nothing. PR title:
  `feat(runtime-temporal): SMA-460 add a claim-check payload codec`.
- No version is changed by hand. release-plz makes the bump.
- `prost` and `sha2` become regular dependencies of the crate. Both are
  already in `[workspace.dependencies]`.
- The change uses no new `paigasus-helikon-core` API.

## 10. Decisions by the author of this document

Sven did not decide these. He can change each of them.

1. The default threshold is 64 KiB. A lower value keeps less data in the
   history before the first offload; the cost is one store call for each
   payload of medium size.
2. The threshold compares `payload.data.len()`, not the encoded length.
3. A store call has a limit of 2 s and gets 3 attempts.
4. A codec error message never holds the text of the store error.
5. The codec verifies the hash on each read.
6. The encoding name is `binary/helikon-claim-check`. The reference has a
   version field and sets `external_payloads`.
7. The live event page size stays as it is.
8. The runner sorts a transient store error as an outage (section 5.11).
   This is the only change outside the new module.
9. `with_threshold` accepts each value. The server limit is a server
   setting that the codec cannot read.

## 11. Left to the builder

- The internal layout of the module (one file or a small directory).
- The exact text of the error messages, within the rule of section 5.6.
- The name and the content of the test blob of `verify_store`.
