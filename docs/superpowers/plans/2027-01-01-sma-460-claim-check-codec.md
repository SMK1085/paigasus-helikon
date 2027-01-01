# SMA-460 Claim-Check Payload Codec Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an opt-in claim-check `PayloadCodec` to `paigasus-helikon-runtime-temporal`, so that a payload above a threshold goes to a blob store and the Temporal history holds a small reference.

**Architecture:** A new public module `claim_check` holds the domain types (`BlobKey`, `BlobStore`, two stores) and the codec. The caller builds the `DataConverter` from the codec and gives it to the Temporal `Client`; the workflow, the driver and the activity envelopes do not change. One change outside the module: the runner sorts a transient store error of the client as an outage.

**Tech Stack:** Rust 1.95, `temporalio-common 1.0.0` (`PayloadCodec`, `DataConverter`), `prost 0.14`, `sha2 0.11`, `tokio` (`fs`, `time`), `uuid`, `async-trait`, `tracing`; `tempfile` for tests.

**Spec:** `docs/superpowers/specs/2027-01-01-sma-460-claim-check-codec-design.md`. Read it before each task. Section numbers below (§) are sections of the spec.

## Global Constraints

- Crate: `crates/paigasus-helikon-runtime-temporal`. No other crate changes. No version is changed by hand.
- Each commit: `<type>(runtime-temporal): SMA-460 <lowercase message>`, and ends with the line `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`.
- Each public item has a `///` doc comment (`missing_docs` is a warning, CI uses `-D warnings`).
- An error message of the codec holds only: the operation (`put`, `get`, `verify`, `parse`), the key if one is known, and a fixed text. Never payload bytes. Never the text of the store error (§5.6).
- The store error goes to `tracing::error!` with `target: "paigasus::runtime_temporal::claim_check"`.
- Exact values: encoding `binary/helikon-claim-check`; reference body `{"v":1,"key":"<64 hex>"}`; `DEFAULT_THRESHOLD_BYTES = 65_536`; `DEFAULT_ATTEMPT_TIMEOUT = 2 s`; 3 attempts; waits 100 ms then 400 ms.
- Style: domain types with private fields, dependencies injected (`Arc<dyn BlobStore>`), no global state.
- No `spawn_blocking`, no blob cache, no deletion of blobs, no change to `LIVE_EVENTS_PAGE_MAX_BYTES`.
- Gates to run before the last commit of each task:
  `cargo fmt --all -- --check`,
  `cargo clippy -p paigasus-helikon-runtime-temporal --all-features --all-targets -- -D warnings`,
  `cargo test -p paigasus-helikon-runtime-temporal --all-features`.
- Do not run `git stash`. Do not `cd` out of the worktree.

## Decisions of this plan (not in the spec)

- A blob that is still `NotFound` after 3 attempts gives an error with `is_transient() == false`. Reason: the usual cause is a deleted blob or a wrong store, and a wait of 5 minutes in the runner does not repair that.
- Module layout: `src/claim_check/mod.rs` (module docs, constants, re-exports), `store.rs`, `fs_store.rs`, `error.rs`, `codec.rs`.
- The test blob of `verify_store` is the fixed bytes `b"paigasus-helikon claim-check store verification"`.

## File Structure

| File | Responsibility |
|---|---|
| `src/claim_check/mod.rs` (create) | Module docs (use, rollout, lifetime, encryption order), constants, re-exports |
| `src/claim_check/store.rs` (create) | `BlobKey`, `BlobStoreError`, `BlobStore`, `MemoryBlobStore` |
| `src/claim_check/fs_store.rs` (create) | `FsBlobStore` |
| `src/claim_check/error.rs` (create) | `ClaimCheckError`, `has_transient_store_error` |
| `src/claim_check/codec.rs` (create) | `ClaimCheckCodec`, the reference format, retries |
| `src/lib.rs` (modify) | `pub mod claim_check;`, crate docs |
| `src/outage.rs`, `src/live.rs` (modify) | Sort a transient store error as transient |
| `Cargo.toml` (modify) | `prost`, `sha2` as dependencies; `tempfile` as dev-dependency |
| `tests/temporal_live.rs` (modify) | Harness data converter, two live tests |
| `README.md`, `CHANGELOG.md`, `docs/book/src/concepts/runtimes.md` (modify) | Documents |

All paths without a prefix are below `crates/paigasus-helikon-runtime-temporal/`.

## Review Focus

Inputs that the spec implies but its test list (§7) does not name. Each has a test in the task that owns the code.

1. A reference in the history whose `key` is not 64 hex characters (for example `../../etc/passwd`): the decode returns a `parse` error and the store gets 0 calls. (Task 3)
2. A blob whose hash is correct but whose bytes are not a protobuf `Payload`: the decode returns a non-transient error and does not panic. (Task 3)
3. A reference whose data is larger than the threshold (`with_threshold(0)`): a second encode returns it with no change. Also: an empty payload list gives an empty list, and a payload with empty data stays with threshold 0. (Task 3)
4. Two `put` calls of the same key at the same time on one `FsBlobStore`: the two succeed, the file has the correct bytes, no temporary file stays. (Task 2)
5. A `put` that fails in the middle of a list: the encode returns the error and no partial list. (Task 4)

---

### Task 1: Blob store domain types and the in-memory store

**Files:**
- Create: `src/claim_check/mod.rs`, `src/claim_check/store.rs`
- Modify: `src/lib.rs` (add `pub mod claim_check;` with a `///` line, between `mod activity_input;` and `pub mod driver;`), `Cargo.toml`

**Interfaces:**
- Produces (all re-exported from `claim_check`):

```rust
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlobKey(String);
impl BlobKey {
    pub fn as_str(&self) -> &str;
    pub(crate) fn of(bytes: &[u8]) -> Self;   // SHA-256, 64 lowercase hex
}
impl std::str::FromStr for BlobKey { type Err = InvalidBlobKey; }
impl std::fmt::Display for BlobKey;
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a blob key must be 64 lowercase hex characters")]
pub struct InvalidBlobKey;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BlobStoreError {
    #[error("the store has no blob with this key")]
    NotFound,
    #[error("blob store failure: {0}")]
    Other(#[source] Box<dyn std::error::Error + Send + Sync>),
}

#[async_trait::async_trait]
pub trait BlobStore: Send + Sync + 'static {
    async fn put(&self, key: &BlobKey, bytes: &[u8]) -> Result<(), BlobStoreError>;
    async fn get(&self, key: &BlobKey) -> Result<Vec<u8>, BlobStoreError>;
}

#[derive(Debug, Default)]
pub struct MemoryBlobStore { /* std::sync::Mutex<HashMap<BlobKey, Vec<u8>>> */ }
impl MemoryBlobStore { pub fn new() -> Self; }
```

`InvalidBlobKey` is one more public type than §5.1 lists; `FromStr` needs an error type. Its message holds no part of the input.

- [ ] **Step 1: Move the dependencies.** In `Cargo.toml`: add `prost = { workspace = true }` and `sha2 = { workspace = true }` to `[dependencies]`, remove `prost` from `[dev-dependencies]`, add `tempfile = { workspace = true }` to `[dev-dependencies]`.

- [ ] **Step 2: Write the failing tests** in `store.rs` (`#[cfg(test)] mod tests`):

```rust
#[test]
fn a_key_is_the_sha256_of_the_bytes() {
    assert_eq!(
        BlobKey::of(b"abc").as_str(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}
#[test]
fn from_str_accepts_only_64_lowercase_hex() {
    let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(good.parse::<BlobKey>().unwrap().to_string(), good);
    for bad in [
        "", &good[..63], &format!("{good}0"), &good.to_uppercase(),
        &format!("../{}", &good[3..]), &format!("{}/{}", &good[..31], &good[32..]),
        &format!("{}g", &good[..63]),
    ] {
        assert_eq!(bad.parse::<BlobKey>(), Err(InvalidBlobKey), "{bad}");
    }
}
#[tokio::test]
async fn the_memory_store_returns_what_it_got() {
    let store = MemoryBlobStore::new();
    let key = BlobKey::of(b"abc");
    assert!(matches!(store.get(&key).await, Err(BlobStoreError::NotFound)));
    store.put(&key, b"abc").await.unwrap();
    store.put(&key, b"abc").await.unwrap();
    assert_eq!(store.get(&key).await.unwrap(), b"abc");
}
```

- [ ] **Step 3: Run** `cargo test -p paigasus-helikon-runtime-temporal --all-features claim_check::store`. Expected: does not compile (types missing).

- [ ] **Step 4: Implement** the types of the Interfaces block. Write the hex with `write!(s, "{b:02x}")`; no new dependency. The trait docs hold the contract of §5.1 word for word ("must not skip the write because the key exists"). The `MemoryBlobStore` docs say that it does not work between two processes. `mod.rs` holds a short module doc for now (Task 6 completes it) and the re-exports.

- [ ] **Step 5: Run** the same command. Expected: 3 tests pass. Run the gates.

- [ ] **Step 6: Commit** `feat(runtime-temporal): SMA-460 add the blob store trait and the in-memory store`.

---

### Task 2: The filesystem store

**Files:**
- Create: `src/claim_check/fs_store.rs`
- Modify: `src/claim_check/mod.rs` (re-export)

**Interfaces:**
- Consumes: `BlobKey`, `BlobStore`, `BlobStoreError` (Task 1).
- Produces:

```rust
#[derive(Debug, Clone)]
pub struct FsBlobStore { /* root: PathBuf */ }
impl FsBlobStore {
    pub fn open(root: impl Into<PathBuf>) -> std::io::Result<Self>;
}
impl BlobStore for FsBlobStore { /* ... */ }
```

- [ ] **Step 1: Write the failing tests** in `fs_store.rs`. Each uses `tempfile::tempdir()`. `K` is `BlobKey::of(b"blob")`; `path(root, &K)` is `<root>/<K[..2]>/<K>`.

| Test name | Assertions |
|---|---|
| `open_fails_for_a_missing_path_and_for_a_file` | `open(dir.join("no"))` is `Err`; `open(<a file>)` is `Err`; after the failed calls `dir.join("no")` does not exist |
| `two_instances_on_one_directory_share_a_blob` | `a.put(&K, b"blob")`, then `b.get(&K)` equals `b"blob"`; the file is at `path(root, &K)` |
| `a_second_put_makes_the_file_newer` | After the first `put`, set the file mtime to `now - 1 h` with `File::set_modified`. After the second `put`, the mtime is less than 60 s old |
| `a_put_repairs_a_file_with_wrong_content` | Write `b"bad"` to `path(root, &K)` by hand; `put(&K, b"blob")`; `get` equals `b"blob"` |
| `get_of_a_missing_key_is_not_found` | `matches!(.., Err(BlobStoreError::NotFound))` |
| `no_temporary_file_stays` | After `put`, the 2-character directory holds exactly 1 entry, and its name is `K` |
| `puts_of_one_key_at_the_same_time_all_succeed` | 16 tasks `put(&K, b"blob")` through `tokio::spawn` on clones; each is `Ok`; `get` equals `b"blob"`; the directory holds exactly 1 entry |
| `the_modes_are_0700_and_0600` (`#[cfg(unix)]`) | The 2-character directory has mode `0o700` and the file `0o600` (`mode() & 0o777`) |

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-runtime-temporal --all-features claim_check::fs_store`. Expected: does not compile.

- [ ] **Step 3: Implement** with `tokio::fs`. The order in `put` is fixed by §5.7:

1. Create `<root>/<2 hex>` if it is missing (unix: mode `0o700` through `DirBuilder`). Never create the root.
2. Write the bytes to `<dir>/.tmp-<uuid v4>` (unix: open with mode `0o600`), then `sync_all`.
3. Rename to `<dir>/<key>`.
4. If the rename fails: read the destination. If it equals `bytes`, set its modification time to now (`std::fs::File::set_modified`) and continue as a success. In each case delete the temporary file. If the destination is not equal, return `BlobStoreError::Other` with the rename error.
5. On unix, open the directory and `sync_all` it.

`get`: `io::ErrorKind::NotFound` becomes `BlobStoreError::NotFound`; each other error becomes `Other`. Build a path only from `BlobKey::as_str()`. The type docs say that each client and each worker must see the same directory, and that the store never deletes.

- [ ] **Step 4: Run** the same command. Expected: 8 tests pass (7 on a non-unix host). Run the gates.

- [ ] **Step 5: Commit** `feat(runtime-temporal): SMA-460 add the filesystem blob store`.

---

### Task 3: The codec: reference format, encode, decode, errors

**Files:**
- Create: `src/claim_check/error.rs`, `src/claim_check/codec.rs`
- Modify: `src/claim_check/mod.rs` (constants, re-exports)

**Interfaces:**
- Consumes: Task 1 types. `Payload` is `temporalio_common::protos::temporal::api::common::v1::Payload` (use the import path that `src/payloads.rs` or the tests of this crate already use). `PayloadCodec`, `PayloadConversionError`, `SerializationContextData` from `temporalio_common::data_converters`.
- Produces:

```rust
// mod.rs
pub const DEFAULT_THRESHOLD_BYTES: usize = 65_536;
pub const DEFAULT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);

// error.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation { Put, Get, Verify, Parse }          // Display: put, get, verify, parse
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cause { Store, Timeout, Missing, Integrity, BadReference, UnknownVersion(u64), BadBlob }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimCheckError { /* operation, key: Option<BlobKey>, cause */ }
impl ClaimCheckError {
    pub(crate) fn new(operation: Operation, key: Option<BlobKey>, cause: Cause) -> Self;
    pub fn is_transient(&self) -> bool;      // true only for Cause::Store and Cause::Timeout
}
impl std::fmt::Display for ClaimCheckError;  // see the fixed texts below
impl std::error::Error for ClaimCheckError;  // no source

// codec.rs
#[derive(Clone)]
pub struct ClaimCheckCodec { /* store: Arc<dyn BlobStore>, threshold, attempt_timeout, read_only */ }
impl ClaimCheckCodec {
    pub fn new(store: Arc<dyn BlobStore>) -> Self;
    pub fn with_threshold(self, bytes: usize) -> Self;
    pub fn read_only(self) -> Self;
}
impl PayloadCodec for ClaimCheckCodec;
impl std::fmt::Debug for ClaimCheckCodec;    // threshold, attempt_timeout, read_only; not the store
```

Display format: `claim check {operation} failed for blob {key}: {text}`, or `claim check {operation} failed: {text}` with no key. Fixed texts:

| Cause | Text |
|---|---|
| `Store` | `the blob store returned an error` |
| `Timeout` | `the blob store did not answer in time` |
| `Missing` | `the blob is not in the store; the usual cause is a store lifetime shorter than the Temporal retention, or a process that uses a different store` |
| `Integrity` | `the content of the blob does not match its key` |
| `BadReference` | `the reference is not valid` |
| `UnknownVersion(n)` | `the reference has the unknown version {n}` |
| `BadBlob` | `the blob is not a payload` |

This task makes exactly one store call for each `put` and `get`. Task 4 adds the time limit and the attempts.

- [ ] **Step 1: Write the test double and the failing tests** in `codec.rs`. The double:

```rust
/// Counts calls; can fail, lose or change blobs. Its error text is STORE_SECRET.
#[derive(Default)]
struct ScriptedStore {
    inner: MemoryBlobStore,
    puts: AtomicU32,
    gets: AtomicU32,
    fail_first: AtomicU32,      // this many first calls (put or get) fail with Other(STORE_SECRET)
    hang: AtomicBool,           // each call waits with no end
    corrupt: AtomicBool,        // get returns the bytes with b'!' appended
    lose: AtomicBool,           // get returns NotFound
}
const STORE_SECRET: &str = "STORE-SECRET /mnt/private/blobs";
const DATA_SECRET: &str = "DATA-SECRET";
fn big() -> Payload;            // metadata {"encoding": b"json/plain", "x": b"y"},
                                // data = a bare JSON string: '"' + DATA_SECRET + 'a' * 100 + '"'
fn codec(store: &Arc<ScriptedStore>) -> ClaimCheckCodec;   // new(store).with_threshold(16)
async fn encode(c: &ClaimCheckCodec, p: Vec<Payload>) -> Result<Vec<Payload>, PayloadConversionError>;
async fn decode(/* same */);    // both pass &SerializationContextData::None
fn claim_error(e: &PayloadConversionError) -> &ClaimCheckError;   // downcast of the EncodingError box
```

| Test name | Assertions |
|---|---|
| `a_large_payload_becomes_a_reference_and_comes_back` | The encoded payload has `metadata["encoding"] == b"binary/helikon-claim-check"`; `data` parses as JSON with exactly the keys `v == 1` and `key` (64 hex); `external_payloads.len() == 1` and `size_bytes == big().encode_to_vec().len() as i64`; `key == BlobKey::of(&big().encode_to_vec())`; the decode returns a payload equal to `big()` |
| `the_threshold_is_inclusive` | `with_threshold(n)` and data of `n` bytes: no change, 0 puts. Data of `n + 1` bytes: a reference, 1 put |
| `read_only_writes_nothing_and_reads_a_reference` | `codec.clone().read_only()` encodes `big()` to `big()`, 0 puts; it decodes the reference of the writing codec to `big()` |
| `decode_passes_a_plain_payload` | For the writing codec and for the read-only codec: the output equals the input, 0 gets |
| `a_mixed_list_keeps_its_order_and_its_length` | `[small, big, small, big2]` encodes to 4 payloads with references at index 1 and 3; the decode gives the input |
| `a_reference_is_not_wrapped_again` | With `with_threshold(0)`: `encode(encode(big))` equals `encode(big)`; the store got 1 put |
| `an_empty_list_and_empty_data_pass` | `encode(vec![])` is `vec![]`; with `with_threshold(0)` a payload with empty data is not changed |
| `a_changed_blob_is_an_integrity_error` | `corrupt` set: the decode is `Err`; `!is_transient()`; the message contains `does not match its key`; 1 get |
| `a_missing_blob_gives_the_lifetime_message` | `lose` set: the message contains `store lifetime shorter than the Temporal retention`; `!is_transient()` |
| `an_unknown_version_gives_its_number` | A reference with data `{"v":7,"key":"<good key>"}`: the message contains `unknown version 7`; 0 gets |
| `a_key_that_is_not_hex_is_a_parse_error` | A reference with `"key":"../../etc/passwd"`: the message starts with `claim check parse failed`; `!is_transient()`; 0 gets |
| `a_blob_that_is_not_a_payload_is_an_error` | Put `[0xff; 40]` under its own correct key in `inner`, decode a hand-made reference to it: `Err`, `!is_transient()`, the message contains `not a payload`, no panic |
| `no_error_message_holds_the_payload_or_the_store_text` | Collect the `to_string()` of the `PayloadConversionError` for: a failed put (`fail_first` 99), a failed get, a changed blob, a missing blob, a bad reference whose data is the bytes of `DATA_SECRET`. No message contains `DATA-SECRET`; no message contains `STORE-SECRET` or `/mnt/private` |
| `a_store_failure_is_transient` | `fail_first` 99: the encode error has `is_transient()` and the operation text `put`; the decode error has `get` |

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-runtime-temporal --all-features claim_check::codec`. Expected: does not compile.

- [ ] **Step 3: Implement.** `encode` and `decode` clone the codec into a `Box::pin(async move { .. })` and process the payloads one after the other in order (§5.3, §5.4). A payload is a reference when `metadata.get("encoding")` equals `b"binary/helikon-claim-check"`. Parse the reference body with a private `#[derive(Deserialize)] struct Reference { v: u64, key: String }`; read `v` before the key. Each parse failure discards the `serde_json` error (it can quote the data). Each store error goes to `tracing::error!(target: "paigasus::runtime_temporal::claim_check", operation, key, error = %e)` and then becomes `Cause::Store`. Wrap each `ClaimCheckError` as `PayloadConversionError::EncodingError(Box::new(err))`.

- [ ] **Step 4: Run** the same command. Expected: 14 tests pass. Run the gates.

- [ ] **Step 5: Commit** `feat(runtime-temporal): SMA-460 add the claim-check codec`.

---

### Task 4: Time limit, attempts, `verify_store`, `into_data_converter`

**Files:**
- Modify: `src/claim_check/codec.rs`

**Interfaces:**
- Consumes: Task 3.
- Produces:

```rust
impl ClaimCheckCodec {
    pub fn with_attempt_timeout(self, timeout: Duration) -> Self;
    pub async fn verify_store(&self) -> Result<(), ClaimCheckError>;
    pub fn into_data_converter(self) -> temporalio_common::data_converters::DataConverter;
}
```

- [ ] **Step 1: Write the failing tests** (`#[tokio::test(start_paused = true)]`, with the `ScriptedStore` of Task 3):

| Test name | Assertions |
|---|---|
| `two_failures_and_then_a_success_is_a_success` | `fail_first` 2: the encode is `Ok`; 3 puts; the paused clock moved 500 ms |
| `three_failures_are_a_transient_error` | `fail_first` 99: the encode is `Err`, transient; exactly 3 puts. The same for the decode with exactly 3 gets |
| `a_missing_blob_gets_three_attempts` | `lose` set: exactly 3 gets, then the `Missing` error |
| `an_integrity_error_gets_one_attempt` | `corrupt` set: exactly 1 get |
| `a_store_that_hangs_ends_with_a_timeout` | `hang` set, default timeout: the encode returns `Err`, transient, the message contains `did not answer in time`; the paused clock moved 6.5 s (3 × 2 s + 100 ms + 400 ms) |
| `the_attempt_timeout_can_change` | `with_attempt_timeout(100 ms)` and `hang`: the clock moved 800 ms |
| `a_failed_put_in_a_list_returns_no_partial_list` | `[big, big2]` where the puts of the second blob fail (`fail_first` is not enough here: add a field `fail_key: Mutex<Option<BlobKey>>` to the double): the result is `Err`, not a list with 1 reference |
| `verify_store_succeeds_also_in_read_only_mode` | `Ok(())` for the writing codec and for `read_only()`; the store got 1 put and 1 get each time |
| `verify_store_fails_when_the_store_loses_the_blob` | `lose` set: `Err`; the message starts with `claim check verify failed`; `!is_transient()` |
| `verify_store_reports_a_store_failure_as_transient` | `fail_first` 99: `Err`, transient, operation text `verify` |
| `the_data_converter_uses_the_codec` | `codec.into_data_converter()` builds (the test only needs to compile and run) |

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-runtime-temporal --all-features claim_check::codec`. Expected: the new tests fail or do not compile.

- [ ] **Step 3: Implement** one private helper and use it for each store call:

```rust
/// Up to 3 attempts, each inside `tokio::time::timeout(self.attempt_timeout, ..)`,
/// with a sleep of 100 ms and then 400 ms between them.
/// `Err(NotFound)` counts as a failed attempt. The last failure decides the cause:
/// timeout -> Cause::Timeout, NotFound -> Cause::Missing, Other -> Cause::Store.
async fn attempt<T, F, Fut>(&self, operation: Operation, key: &BlobKey, call: F)
    -> Result<T, ClaimCheckError>
where F: Fn() -> Fut, Fut: Future<Output = Result<T, BlobStoreError>>;
```

`verify_store` writes the fixed test blob under its own key, reads it back and compares the hash. Each error of it has `Operation::Verify`. It ignores `read_only`. `into_data_converter` is `DataConverter::new(PayloadConverter::default(), DefaultFailureConverter, self)`; use the default converter values that `DataConverter::default()` uses in `temporalio-common-1.0.0/src/data_converters.rs`.

- [ ] **Step 4: Run** the same command. Expected: all codec tests pass (25). Run the gates.

- [ ] **Step 5: Commit** `feat(runtime-temporal): SMA-460 limit and repeat the store calls of the codec`.

---

### Task 5: The runner sorts a transient store error as an outage

**Files:**
- Modify: `src/claim_check/error.rs`, `src/outage.rs` (`classify_result`, line 65), `src/live.rs` (`classify`, line 79)

**Interfaces:**
- Consumes: `ClaimCheckError`, `Operation`, `Cause` (Task 3).
- Produces: `pub(crate) fn has_transient_store_error(err: &(dyn std::error::Error + 'static)) -> bool` in `error.rs`. It walks `err` and each `source()` and returns `true` if one of them is a `ClaimCheckError` with `is_transient()`.

- [ ] **Step 1: Check the premise (§5.11).** Read, in `~/.cargo/registry/src/index.crates.io-*/temporalio-client-1.0.0/src/`, the code path of `get_result` and of the query call. Confirm that a codec decode error arrives as `WorkflowGetResultError::PayloadConversion(e)` and `WorkflowQueryError::PayloadConversion(e)` with the original `PayloadConversionError` value (through `?` / `From`), and not as a string. `errors.rs:320` has `PayloadConversion(#[from] PayloadConversionError)`, which keeps the source. **If a path makes a string from the error, stop and report `BLOCKED` with the file and the line. Do not invent a different mechanism.**

- [ ] **Step 2: Write the failing tests.**

In `error.rs`:

```rust
#[test]
fn the_source_chain_is_searched() {
    let transient = ClaimCheckError::new(Operation::Get, None, Cause::Store);
    let permanent = ClaimCheckError::new(Operation::Get, None, Cause::Integrity);
    let wrap = |e: ClaimCheckError| PayloadConversionError::EncodingError(Box::new(e));
    assert!(has_transient_store_error(&wrap(transient.clone())));
    assert!(has_transient_store_error(&WorkflowGetResultError::PayloadConversion(wrap(transient))));
    assert!(!has_transient_store_error(&wrap(permanent)));
    assert!(!has_transient_store_error(&PayloadConversionError::WrongEncoding));
}
```

In `outage.rs` (`mod tests`), `a_transient_store_error_of_the_result_is_transient`: `classify_result` of `PayloadConversion(wrap(Cause::Timeout))` is `WaitFailure::Transient(_)`; of `PayloadConversion(wrap(Cause::Missing))` is `WaitFailure::Unreadable(_)`; of `PayloadConversion(WrongEncoding)` is `WaitFailure::Unreadable(_)`.

In `live.rs`, extend `classify_maps_each_error`: `WorkflowQueryError::PayloadConversion(wrap(Cause::Store))` is `QueryFailure::Transient(_)`; with `Cause::Integrity` it is `QueryFailure::Permanent(_)`. The assertion for `WrongEncoding` that exists stays.

- [ ] **Step 3: Run** `cargo test -p paigasus-helikon-runtime-temporal --all-features -- the_source_chain a_transient_store_error classify_maps`. Expected: FAIL.

- [ ] **Step 4: Implement.** `classify_result`: a new arm before the fallback arm, `WorkflowGetResultError::PayloadConversion(_) if has_transient_store_error(err) => WaitFailure::Transient(err.to_string())`. `classify` in `live.rs`: the same guard on the `PayloadConversion` arm, giving `QueryFailure::Transient`. Change nothing else; `classify_probe` and `runner.rs:130` stay.

- [ ] **Step 5: Run** `cargo test -p paigasus-helikon-runtime-temporal --all-features`. Expected: all pass, with no change to a test that exists. Run the gates.

- [ ] **Step 6: Commit** `feat(runtime-temporal): SMA-460 sort a transient blob store error as an outage`.

---

### Task 6: Documents

**Files:**
- Modify: `src/claim_check/mod.rs` (module docs), `src/lib.rs` (crate docs), `README.md`, `CHANGELOG.md`, `docs/book/src/concepts/runtimes.md` (line 69)

**Interfaces:** Consumes the public API of Tasks 1 to 4. Produces no code.

- [ ] **Step 1: Module docs of `claim_check`.** Sections, in this order: what it does and that it is opt-in; a `no_run` example that is the "Use" block of §5.1 (it must compile as a doc test; hide the connection setup with `#` lines as the crate-level examples do); "Rollout" and "Rollback" with the steps and the table of §5.9; "Blob lifetime" (§5.8, with `RunConfig::timeout`); "Limits and behavior" (§6, each bullet); "Live events" (§5.10); "Encryption" (§5.12, with an example codec that calls the two in the correct order, as `ignore` or `no_run`).

- [ ] **Step 2: Crate docs in `lib.rs`.**
  - Replace the section "Payload Budget and Conversation Size" (lines 561 to 583). New content: the case without the claim check (keep the 1.5 MB budget, the strategies and the `Ctx` seed paragraph; correct the sentence "will fail its activity outright": the activity fails with a retryable `PayloadsTooLarge` failure, so with the default retry policy it retries with no end, and with a finite attempt limit the model gets a tool error); the case with the claim check (a short summary and a link to [`claim_check`]); a last sentence that keeps conversation compaction as follow-up work (SMA-1166). Remove the sentence that names the claim check as follow-up work.
  - In "Retry Semantics and Tool Idempotency", subsection "Crash-retry vs error-retry": add one paragraph. A blob store failure that is longer than the attempts of the codec, while a tool result is encoded, fails the activity attempt after the tool ran. The server then runs the tool again. The idempotency rule is the same.
  - In "Worker-Side Posture and Security Boundary": add one paragraph. The blob store is a second persistence boundary with the same content as the history. The access rules of the namespace do not protect it. The deletion of a workflow does not delete its blobs.

- [ ] **Step 3: `README.md`.** Add a section `## Large payloads (claim check)` after `## Server outages`: 2 sentences on the problem, the use example (no version numbers), the two rollout steps, one sentence on the blob lifetime rule, a link to the module docs on docs.rs.

- [ ] **Step 4: `docs/book/src/concepts/runtimes.md`, line 69.** Keep the 1.5 MB budget as the case without the claim check. Add: `claim_check::ClaimCheckCodec` with a `BlobStore` (`FsBlobStore`, `MemoryBlobStore`) removes the limit of one payload; it does not decrease the number of bytes; turn it on in two steps (`read_only()` first). Do not write a count of stores in prose (`scripts/check-book-sync.sh` rejects counts).

- [ ] **Step 5: `CHANGELOG.md`.** Under `## [Unreleased]` add an upgrade note in the form that the `0.9.0` entry uses: the claim check is opt-in; a fleet that runs must deploy `read_only()` with `verify_store()` on each client and each worker first, then deploy without `read_only()`; a process without the codec cannot read a reference.

- [ ] **Step 6: Verify.**

```bash
RUSTDOCFLAGS="-D warnings" cargo doc -p paigasus-helikon-runtime-temporal --all-features --no-deps
cargo test -p paigasus-helikon-runtime-temporal --all-features --doc
bash scripts/check-book-sync.sh
node node_modules/.bin/markdownlint-cli2 2>/dev/null || echo "markdownlint not installed here: report it, do not install it"
```

Expected: the first three succeed. If `mdbook` is installed, also run `mdbook build docs/book`. Report each check that could not run.

- [ ] **Step 7: Commit** `docs(runtime-temporal): SMA-460 document the claim check`.

---

### Task 7: Live tests

**Files:**
- Modify: `tests/temporal_live.rs`

**Interfaces:**
- Consumes: `ClaimCheckCodec`, `FsBlobStore` through `paigasus_helikon_runtime_temporal::claim_check`.
- Produces (test helpers):

```rust
/// [`connect`] with a data converter. `None` gives the default converter.
async fn connect_converted(addr: &str, converter: Option<DataConverter>) -> Client;
/// A converter with a claim-check codec on a new `FsBlobStore` instance at `root`.
fn claim_check_converter(root: &Path) -> DataConverter;
/// A tool that returns a string of `BIG_RESULT_BYTES` bytes.
struct BigResultTool { /* schema, calls: Arc<AtomicU32> */ }
const BIG_RESULT_BYTES: usize = 3 * 1024 * 1024;
```

- [ ] **Step 1: Extend the harness.** `WorkerKnobs` gets the field `blob_root: Option<PathBuf>` (`None` at each existing site). `start_worker_with` connects with `connect_converted(&addr, knobs.blob_root.as_deref().map(claim_check_converter))`. The worker and the client thus each build their own `FsBlobStore` instance. The tool result is `"x"` repeated, with the prefix `BIG-RESULT:` so that an assertion can identify it.

- [ ] **Step 2: Write the two tests** (both start with `let Some(addr) = gate() else { return };`, as each test in the file):

`a_large_tool_result_completes_with_the_claim_check`:
- A `tempfile::tempdir()` as the blob root; worker knobs with `blob_root: Some(root)`, `tool_max_attempts: 2`; the runner client from `connect_converted(&addr, Some(claim_check_converter(root)))`.
- `scripted_model(Some("bigresult"), "done")`.
- Assert: the run returns `Ok`; `tool_result_seen(&requests)` starts with `BIG-RESULT:` and has at least `BIG_RESULT_BYTES` bytes; the tool ran exactly 1 time; the blob root holds at least 1 file below a 2-character directory.

`a_large_tool_result_fails_without_the_claim_check`:
- The same run with `blob_root: None` and a default client.
- Assert: the run returns (it must not hang; `tool_max_attempts: 2`); `tool_result_seen(&requests)` starts with `tool activity failed:` and does not contain `BIG-RESULT:`. If `last_failure_type_of_activity` (line 991) can read the failure of `invoke_tool`, also assert that its cause names `PayloadsTooLarge`; if the failure has no type (spec fact 7), assert on the failure message instead and say so in a comment.

- [ ] **Step 3: Run without a server.** `cargo test -p paigasus-helikon-runtime-temporal --all-features --test temporal_live`. Expected: compiles, and each test prints `SKIPPED`.

- [ ] **Step 4: Run with a server, if `temporal` is installed.**

```bash
command -v temporal && temporal server start-dev --headless --port 7233 &
TEMPORAL_TEST_SERVER=localhost:7233 HELIKON_REQUIRE_TEMPORAL=1 \
  cargo test -p paigasus-helikon-runtime-temporal --all-features --test temporal_live -- a_large_tool_result
```

Expected: 2 tests pass. Stop the server that this step started, by its process id. If `temporal` is not installed, do not install it: report that the live tests compiled and were skipped, and that the `temporal-it` job of the PR runs them.

- [ ] **Step 5: Run the gates and commit** `test(runtime-temporal): SMA-460 add live tests for the claim check`.

---

## After the last task

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-features --all-targets -- -D warnings
cargo test --workspace --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
```

Expected: each command succeeds.
