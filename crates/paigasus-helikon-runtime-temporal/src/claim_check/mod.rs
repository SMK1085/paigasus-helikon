//! The claim check: a large payload goes to a blob store, and the Temporal
//! history holds only a small reference to it.
//!
//! Temporal limits the size of one payload. Each `call_model` activity input
//! holds the full conversation, so a long run or one large tool result reaches
//! that limit. [`ClaimCheckCodec`] is a Temporal `PayloadCodec` that moves a
//! payload with more than [`DEFAULT_THRESHOLD_BYTES`] of data to a
//! [`BlobStore`]. The workflow code does not change.
//!
//! The claim check is opt-in. This crate takes a connected client, so it cannot
//! install the codec. You must give it to each client and to each worker.
//! Without it, each byte on the wire is the same as before.
//!
//! The crate has two stores. [`FsBlobStore`] is a directory that each client and
//! each worker sees. [`MemoryBlobStore`] is for tests and for one process. An S3
//! store is follow-up work (SMA-1167).
//!
//! # Use
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use paigasus_helikon_runtime_temporal::claim_check::{ClaimCheckCodec, FsBlobStore};
//! use temporalio_client::{Client, ClientOptions, Connection, ConnectionOptions};
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # let target = url::Url::parse("http://localhost:7233")?;
//! # let connection = Connection::connect(ConnectionOptions::new(target).build()).await?;
//! let store = Arc::new(FsBlobStore::open("/mnt/helikon/blobs")?);
//! let codec = ClaimCheckCodec::new(store);
//! codec.verify_store().await?;
//! let options = ClientOptions::new("default")
//!     .data_converter(codec.into_data_converter())
//!     .build();
//! let client = Client::new(connection, options)?;
//! // Give `client` to TemporalRunner::new and to the worker builder, as before.
//! # Ok(())
//! # }
//! ```
//!
//! Use a subdirectory inside the mount as the root, not the mount point. A mount
//! point with no mount is usually an empty directory that exists, and the store
//! then writes to the local disk.
//!
//! # Rollout
//!
//! A fleet that runs now must use two deploy steps. No drain is necessary.
//!
//! 1. Deploy each client and each worker with
//!    [`ClaimCheckCodec::read_only`], and call
//!    [`ClaimCheckCodec::verify_store`] at start. No reference exists yet. Each
//!    process can now read one. `verify_store` writes a small test blob, also in
//!    read-only mode, and reads it back.
//! 2. Deploy each client and each worker without `read_only()`.
//!
//! `read_only()` changes a codec that you made:
//! `let codec = ClaimCheckCodec::new(store).read_only();`
//!
//! `verify_store` proves that this process can write to and read from its own
//! configured store. It does not prove that two processes use the same store.
//!
//! On unix, each client and each worker that uses an [`FsBlobStore`] must run as
//! the same user, because of the file modes that the store sets.
//!
//! This table shows what occurs when a process without the codec gets a
//! reference.
//!
//! | Process without the codec | Result |
//! |---|---|
//! | A worker gets the workflow input | The workflow task fails and the server tries it again with no limit. The run waits for a worker with the codec. |
//! | A worker gets an activity input | The attempt fails with a retryable failure. The task waits for a worker with the codec, within `maximum_attempts`. |
//! | A workflow worker gets the result of `call_model` or `render_instructions` | The run ends as `AgentFailed`, with no retry. |
//! | A workflow worker gets the result of `invoke_tool` | The model gets a tool error for a tool call that succeeded, and the run continues. The model can call the tool again. |
//! | A client gets the run result | The runner cannot read the result. The run ends with `RunOutcomeUnknown` at once. |
//! | A client gets a live event page | The live events stop. The events arrive at the end of the run. |
//!
//! The threshold ([`ClaimCheckCodec::with_threshold`]) can change at any time.
//! It changes only what a process writes, and each process with the codec reads
//! each reference.
//!
//! # Rollback
//!
//! 1. Stop new runs.
//! 2. Keep the codec in write mode until each run on the task queue has ended. A
//!    run with a large conversation cannot continue in read-only mode.
//! 3. Change to `read_only()`.
//! 4. Keep `read_only()` until the Temporal retention has passed. A closed run
//!    with references is not readable without the codec.
//!
//! # Blob lifetime
//!
//! The codec never deletes a blob. A key is the hash of a blob, so two runs can
//! share one blob, and the codec cannot know the last reader. Do not expect that
//! equal payloads always share one blob. The protobuf encoding of the metadata
//! map has no fixed order, so the key can differ.
//!
//! Set a lifetime rule on the store, by the age of the blob. Each `put` makes
//! the blob new. The rule must keep a blob longer than the Temporal retention of
//! the namespace plus the longest run. A run has no upper limit by default. Thus
//! set [`RunConfig::timeout`](paigasus_helikon_core::RunConfig::timeout) when
//! you use the claim check, and use that value in the rule.
//!
//! A deleted blob makes its run impossible to replay and its result impossible
//! to read.
//!
//! A reset of a workflow makes a new run that uses
//! references of the first run again, with no new `put`. Those blobs keep their
//! first age, but the new run starts a new retention period. If you reset runs,
//! add to the rule the age that a run can have when you reset it.
//!
//! With [`FsBlobStore`], your lifetime rule must also remove the `.tmp-<uuid>`
//! files that a `put` that is cut off can leave.
//!
//! # Limits and behavior
//!
//! With the claim check on:
//!
//! - The Temporal payload limit no longer limits one payload.
//! - The history holds about 150 bytes for each offloaded payload. Payloads
//!   below the threshold stay in the history and still count for the total
//!   history limit of the server (50 MB by default).
//! - Each `call_model` input is still the full conversation. The blob store thus
//!   gets a number of bytes that grows with the square of the number of turns. A
//!   run of 50 turns with 50 KB for each turn writes about 64 MB. Conversation
//!   compaction in one run is follow-up work (SMA-1166).
//! - The limits that stay are the context window of the model, the memory of the
//!   worker, and the gRPC message limit for the sum of the payloads in one
//!   workflow task.
//! - Each offloaded activity start on a worker waits for one `get`. The activity
//!   poll loop gives out the tasks in sequence, so a slow store limits the start
//!   rate of a worker. The same loop also delivers cancellations, so a slow
//!   store delays them.
//! - The Temporal Web UI shows the reference, not the content. To read the
//!   content, get the blob by its key.
//!
//! One store call has a time limit of [`DEFAULT_ATTEMPT_TIMEOUT`]
//! ([`ClaimCheckCodec::with_attempt_timeout`] changes it). `put` and `get` get
//! up to 3 attempts, with a wait of 100 ms and then 400 ms. With the default
//! limit, the worst case for one payload is 6.5 s. Several offloaded payloads in
//! one task add up, against the workflow task timeout of 10 s.
//!
//! A replay runs the codec again. A worker replays a workflow after a worker
//! restart, after a deploy, after an eviction from the workflow cache, and for a
//! query that reaches a worker without the run in its cache. The codec then runs
//! for the whole history: one `get` for each offloaded activity result and one
//! full `put` for each offloaded activity input, in sequence, inside one
//! workflow task.
//!
//! - The blob store gets the bytes of all offloaded inputs again on each replay.
//!   The 64 MB above is the number without a replay.
//! - A replay must fit in the workflow task timeout. It is 10 s by default, and
//!   this crate does not set it. Rule of thumb: the store time for one turn,
//!   multiplied by the number of turns, must stay below it. With about 200 ms of
//!   store time for one turn, a run reaches 10 s at 50 turns.
//! - The server gives out a task that timed out again. That task can time out
//!   again, so the run then makes no progress.
//! - Use a fast store close to the workers.
//! - Keep runs short enough with
//!   [`RunConfig::max_turns`](paigasus_helikon_core::RunConfig::max_turns).
//! - Keep runs in the workflow cache of the worker. The cache of the SDK holds
//!   1000 runs by default, and this crate has no setting for it. Run enough
//!   workers that the open runs of each worker fit.
//!
//! A codec error holds the operation, the key if one is known, and a fixed text.
//! It holds no payload bytes and no text of the store error, because it can go
//! into the history. The store error goes to `tracing` with the target
//! `paigasus::runtime_temporal::claim_check`: at the `WARN` level for an attempt
//! that the codec tries again, and at the `ERROR` level for the last failed
//! attempt.
//!
//! [`ClaimCheckError::is_transient`] is `true` for an error or a timeout of a
//! store call. A `NotFound` answer to a write is such an error. It is `false`
//! for a blob that is still not found after the attempts of a read (the blob is
//! gone, or the process uses a different store), for a changed blob and for a
//! reference that the codec cannot read.
//!
//! When the store fails:
//!
//! - A short failure costs retries in the codec and no more.
//! - A longer failure while a tool result is encoded fails the activity attempt
//!   after the tool ran. The server then runs the tool again, if the retry
//!   policy permits it. Your tools must obey the idempotency rule of the
//!   [crate docs](crate#retry-semantics-and-tool-idempotency).
//! - A failure while a client starts a run makes the start return an error.
//! - While a client cannot read the run result because of a transient store
//!   error, the runner tries again. It gives up with `RunOutcomeUnknown` when
//!   the store has failed for the outage limit (reason: limit reached; see
//!   [Server Outages](crate#server-outages)). A limit of zero turns the retry
//!   off. A transient store error of the client on a live events query makes the
//!   runner poll again. If the worker cannot store the query page, the query
//!   fails on the worker. The runner counts that as a failed handler. After 3
//!   such failures in sequence the live events stop, and the events arrive at
//!   the end of the run.
//! - A blob that is gone or changed fails each read. Get the key from the error
//!   on the tracing target.
//!   - A workflow task that cannot decode is retried with no limit, whatever the
//!     retry policy.
//!   - An activity that cannot decode its input fails on each attempt. With the
//!     default retry policy it retries with no end, and you must terminate the
//!     run.
//!   - With a finite `maximum_attempts` the attempts run out. For `call_model`
//!     the run then ends as failed. For `invoke_tool` the model gets a tool
//!     error. `render_instructions` has no retry setting, so it always retries
//!     with no end.
//!   - A client cannot read the run result, and the run ends with
//!     `RunOutcomeUnknown` at once.
//!
//! # Live events
//!
//! The worker also encodes the result of the live events query. A page can hold
//! up to 1 MiB, which is more than the default threshold. A large page thus
//! becomes a blob that no history references. Your lifetime rule removes it.
//!
//! # Encryption
//!
//! A `DataConverter` holds one codec. To encrypt also, write a codec that calls
//! the two in this order:
//!
//! - Encode: encrypt, then [`ClaimCheckCodec`] encode.
//! - Decode: [`ClaimCheckCodec`] decode, then decrypt.
//!
//! The blob is then encrypted. The other order stores the blob as plain text and
//! encrypts only the reference. Return a claim-check error with no change, so
//! that the runner can still sort a transient store error.
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use futures::future::BoxFuture;
//! use paigasus_helikon_runtime_temporal::claim_check::{ClaimCheckCodec, ClaimCheckError};
//! use temporalio_common::data_converters::{
//!     DataConverter, DefaultFailureConverter, PayloadCodec, PayloadConversionError,
//!     PayloadConverter, SerializationContextData,
//! };
//! use temporalio_common::protos::temporal::api::common::v1::Payload;
//!
//! struct EncryptedClaimCheck {
//!     encryption: Arc<dyn PayloadCodec + Send + Sync>,
//!     claim_check: ClaimCheckCodec,
//! }
//!
//! impl PayloadCodec for EncryptedClaimCheck {
//!     fn encode(
//!         &self,
//!         context: &SerializationContextData,
//!         payloads: Vec<Payload>,
//!     ) -> BoxFuture<'static, Result<Vec<Payload>, PayloadConversionError>> {
//!         let encrypted = self.encryption.encode(context, payloads);
//!         let claim_check = self.claim_check.clone();
//!         let context = context.clone();
//!         Box::pin(async move { claim_check.encode(&context, encrypted.await?).await })
//!     }
//!
//!     fn decode(
//!         &self,
//!         context: &SerializationContextData,
//!         payloads: Vec<Payload>,
//!     ) -> BoxFuture<'static, Result<Vec<Payload>, PayloadConversionError>> {
//!         let fetched = self.claim_check.decode(context, payloads);
//!         let encryption = Arc::clone(&self.encryption);
//!         let context = context.clone();
//!         Box::pin(async move { encryption.decode(&context, fetched.await?).await })
//!     }
//! }
//!
//! async fn data_converter(
//!     encryption: Arc<dyn PayloadCodec + Send + Sync>,
//!     claim_check: ClaimCheckCodec,
//! ) -> Result<DataConverter, ClaimCheckError> {
//!     // Check the store before you compose the codecs.
//!     claim_check.verify_store().await?;
//!     let composed = EncryptedClaimCheck {
//!         encryption,
//!         claim_check,
//!     };
//!     // Give this to `ClientOptions::data_converter`.
//!     Ok(DataConverter::new(
//!         PayloadConverter::default(),
//!         DefaultFailureConverter::default(),
//!         composed,
//!     ))
//! }
//! # fn main() {}
//! ```

mod codec;
pub(crate) mod error;
mod fs_store;
mod store;

use std::time::Duration;

pub use codec::ClaimCheckCodec;
pub use error::ClaimCheckError;
pub use fs_store::FsBlobStore;
pub use store::{BlobKey, BlobStore, BlobStoreError, InvalidBlobKey, MemoryBlobStore};

/// The default size above which the data of a payload goes to the store: 64 KiB.
pub const DEFAULT_THRESHOLD_BYTES: usize = 65_536;

/// The default time limit of one store call.
pub const DEFAULT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);
