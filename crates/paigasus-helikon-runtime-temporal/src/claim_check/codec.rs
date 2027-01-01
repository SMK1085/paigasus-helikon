//! The claim-check codec and its reference format.

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use prost::Message as _;
use serde::Deserialize;
use temporalio_common::data_converters::{
    DataConverter, DefaultFailureConverter, PayloadCodec, PayloadConversionError, PayloadConverter,
    SerializationContextData,
};
use temporalio_common::protos::temporal::api::common::v1::{
    payload::ExternalPayloadDetails, Payload,
};

use super::error::{Cause, ClaimCheckError, Operation};
use super::{BlobKey, BlobStore, BlobStoreError, DEFAULT_ATTEMPT_TIMEOUT, DEFAULT_THRESHOLD_BYTES};

/// The payload metadata key of the encoding.
const ENCODING_KEY: &str = "encoding";

/// The encoding of a reference payload.
const REFERENCE_ENCODING: &[u8] = b"binary/helikon-claim-check";

/// The version of the reference body.
const REFERENCE_VERSION: u64 = 1;

/// The waits between the attempts of one store call. There is one more
/// attempt than there are waits.
const RETRY_WAITS: [Duration; 2] = [Duration::from_millis(100), Duration::from_millis(400)];

/// The blob that [`ClaimCheckCodec::verify_store`] writes.
const VERIFY_BLOB: &[u8] = b"paigasus-helikon claim-check store verification";

/// The body of a reference payload.
#[derive(Deserialize)]
struct Reference {
    v: u64,
    // Any JSON, or none: a later version can change `key`, and it must still
    // report its number.
    #[serde(default)]
    key: serde_json::Value,
}

/// A [`PayloadCodec`] that moves a large payload to a [`BlobStore`].
///
/// The payload that stays is a small reference with the hash of the blob. The
/// decode reads the blob and checks its hash. See the
/// [module docs](crate::claim_check) for the rollout steps, the blob lifetime
/// rule and the failure behavior.
#[derive(Clone)]
pub struct ClaimCheckCodec {
    store: Arc<dyn BlobStore>,
    threshold: usize,
    attempt_timeout: Duration,
    read_only: bool,
}

impl ClaimCheckCodec {
    /// Offload each payload with more than [`DEFAULT_THRESHOLD_BYTES`] of data.
    pub fn new(store: Arc<dyn BlobStore>) -> Self {
        Self {
            store,
            threshold: DEFAULT_THRESHOLD_BYTES,
            attempt_timeout: DEFAULT_ATTEMPT_TIMEOUT,
            read_only: false,
        }
    }

    /// Change the size above which a payload goes to the store.
    ///
    /// The codec compares the length of the payload data with `bytes`.
    #[must_use]
    pub fn with_threshold(mut self, bytes: usize) -> Self {
        self.threshold = bytes;
        self
    }

    /// Read references, but never write one. For the first rollout step.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Change the time limit of one store call.
    #[must_use]
    pub fn with_attempt_timeout(mut self, timeout: Duration) -> Self {
        self.attempt_timeout = timeout;
        self
    }

    /// Write a small test blob and read it back. Also works in read-only mode.
    ///
    /// Call it at start, to see that this process reaches the store.
    ///
    /// # Errors
    ///
    /// The store does not accept the blob, does not return it, or returns
    /// different bytes.
    pub async fn verify_store(&self) -> Result<(), ClaimCheckError> {
        let key = BlobKey::of(VERIFY_BLOB);
        self.attempt(Operation::Verify, &key, Cause::Store, || {
            self.store.put(&key, VERIFY_BLOB)
        })
        .await?;
        let blob = self
            .attempt(Operation::Verify, &key, Cause::Missing, || {
                self.store.get(&key)
            })
            .await?;
        if BlobKey::of(&blob) != key {
            return Err(bad_blob(Operation::Verify, &key, Cause::Integrity));
        }
        Ok(())
    }

    /// A [`DataConverter`] with the default converters and this codec.
    pub fn into_data_converter(self) -> DataConverter {
        DataConverter::new(
            PayloadConverter::default(),
            DefaultFailureConverter::default(),
            self,
        )
    }

    async fn encode_one(&self, payload: Payload) -> Result<Payload, ClaimCheckError> {
        if self.read_only || payload.data.len() <= self.threshold || is_reference(&payload) {
            return Ok(payload);
        }
        let blob = payload.encode_to_vec();
        let key = BlobKey::of(&blob);
        self.attempt(Operation::Put, &key, Cause::Store, || {
            self.store.put(&key, &blob)
        })
        .await?;
        Ok(reference(&key, blob.len()))
    }

    async fn decode_one(&self, payload: Payload) -> Result<Payload, ClaimCheckError> {
        if !is_reference(&payload) {
            return Ok(payload);
        }
        let key = parse_reference(&payload.data)?;
        let blob = self
            .attempt(Operation::Get, &key, Cause::Missing, || {
                self.store.get(&key)
            })
            .await?;
        if BlobKey::of(&blob) != key {
            return Err(bad_blob(Operation::Get, &key, Cause::Integrity));
        }
        // The decode error can quote the blob, so it is dropped.
        Payload::decode(blob.as_slice()).map_err(|_| bad_blob(Operation::Get, &key, Cause::BadBlob))
    }

    /// Make one store call, with a time limit and up to 3 attempts.
    ///
    /// The last failure decides the cause of the error. `not_found` is the
    /// cause for [`BlobStoreError::NotFound`]: a read then has no blob, but a
    /// write only failed. Each failure goes to the log, because the store error
    /// must not leave the process. The last failure is an `ERROR`, and each
    /// failure before it is a `WARN`.
    async fn attempt<T, F, Fut>(
        &self,
        operation: Operation,
        key: &BlobKey,
        not_found: Cause,
        call: F,
    ) -> Result<T, ClaimCheckError>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<T, BlobStoreError>>,
    {
        let mut waits = RETRY_WAITS.into_iter();
        loop {
            let (cause, store_error) =
                match tokio::time::timeout(self.attempt_timeout, call()).await {
                    Ok(Ok(value)) => return Ok(value),
                    Ok(Err(error @ BlobStoreError::NotFound)) => (not_found, Some(error)),
                    Ok(Err(error @ BlobStoreError::Other(_))) => (Cause::Store, Some(error)),
                    Err(_) => (Cause::Timeout, None),
                };
            let error = ClaimCheckError::new(operation, Some(key.clone()), cause);
            let wait = waits.next();
            // The level of a `tracing` callsite is a constant.
            macro_rules! log_failure {
                ($log:ident) => {
                    tracing::$log!(
                        target: "paigasus::runtime_temporal::claim_check",
                        %operation,
                        %key,
                        %error,
                        store_error = store_error.map(tracing::field::display),
                        "a blob store call failed"
                    )
                };
            }
            if wait.is_some() {
                log_failure!(warn);
            } else {
                log_failure!(error);
            }
            match wait {
                Some(wait) => tokio::time::sleep(wait).await,
                None => return Err(error),
            }
        }
    }
}

/// Log and return the error for a blob that the store returned, but that the
/// codec cannot use.
fn bad_blob(operation: Operation, key: &BlobKey, cause: Cause) -> ClaimCheckError {
    let error = ClaimCheckError::new(operation, Some(key.clone()), cause);
    tracing::error!(
        target: "paigasus::runtime_temporal::claim_check",
        %operation,
        %key,
        %error,
        "the blob store returned a bad blob"
    );
    error
}

fn is_reference(payload: &Payload) -> bool {
    payload
        .metadata
        .get(ENCODING_KEY)
        .is_some_and(|encoding| encoding == REFERENCE_ENCODING)
}

/// The reference payload for a blob of `size` bytes under `key`.
fn reference(key: &BlobKey, size: usize) -> Payload {
    Payload {
        metadata: [(ENCODING_KEY.to_owned(), REFERENCE_ENCODING.to_vec())].into(),
        // A key is 64 hex characters, so it needs no JSON escape.
        data: format!(r#"{{"v":{REFERENCE_VERSION},"key":"{key}"}}"#).into_bytes(),
        external_payloads: vec![ExternalPayloadDetails {
            size_bytes: i64::try_from(size).unwrap_or(i64::MAX),
        }],
    }
}

/// The key in the body of a reference.
fn parse_reference(data: &[u8]) -> Result<BlobKey, ClaimCheckError> {
    // The log gets no part of the data, which can be payload content.
    let failed = |cause: Cause| {
        let operation = Operation::Parse;
        tracing::error!(
            target: "paigasus::runtime_temporal::claim_check",
            %operation,
            %cause,
            "the reference could not be read"
        );
        ClaimCheckError::new(operation, None, cause)
    };
    // The JSON error can quote the data, so it is dropped.
    let reference: Reference =
        serde_json::from_slice(data).map_err(|_| failed(Cause::BadReference))?;
    if reference.v != REFERENCE_VERSION {
        return Err(failed(Cause::UnknownVersion(reference.v)));
    }
    reference
        .key
        .as_str()
        .and_then(|key| key.parse().ok())
        .ok_or_else(|| failed(Cause::BadReference))
}

fn conversion_error(error: ClaimCheckError) -> PayloadConversionError {
    PayloadConversionError::EncodingError(Box::new(error))
}

impl PayloadCodec for ClaimCheckCodec {
    fn encode(
        &self,
        _context: &SerializationContextData,
        payloads: Vec<Payload>,
    ) -> BoxFuture<'static, Result<Vec<Payload>, PayloadConversionError>> {
        let codec = self.clone();
        Box::pin(async move {
            let mut encoded = Vec::with_capacity(payloads.len());
            for payload in payloads {
                encoded.push(codec.encode_one(payload).await.map_err(conversion_error)?);
            }
            Ok(encoded)
        })
    }

    fn decode(
        &self,
        _context: &SerializationContextData,
        payloads: Vec<Payload>,
    ) -> BoxFuture<'static, Result<Vec<Payload>, PayloadConversionError>> {
        let codec = self.clone();
        Box::pin(async move {
            let mut decoded = Vec::with_capacity(payloads.len());
            for payload in payloads {
                decoded.push(codec.decode_one(payload).await.map_err(conversion_error)?);
            }
            Ok(decoded)
        })
    }
}

impl fmt::Debug for ClaimCheckCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaimCheckCodec")
            .field("threshold", &self.threshold)
            .field("attempt_timeout", &self.attempt_timeout)
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::Mutex;

    use tokio::time::Instant;

    use super::*;
    use crate::claim_check::MemoryBlobStore;

    const STORE_SECRET: &str = "STORE-SECRET /mnt/private/blobs";
    const DATA_SECRET: &str = "DATA-SECRET";

    /// Counts calls; can fail, lose or change blobs. Its error text is `STORE_SECRET`.
    #[derive(Default)]
    struct ScriptedStore {
        inner: MemoryBlobStore,
        puts: AtomicU32,
        gets: AtomicU32,
        /// This many first calls (put or get) fail.
        fail_first: AtomicU32,
        /// Each call waits with no end.
        hang: AtomicBool,
        /// `get` returns the bytes with `!` appended.
        corrupt: AtomicBool,
        /// `get` returns `NotFound`.
        lose: AtomicBool,
        /// `put` returns `NotFound`.
        deny_put: AtomicBool,
        /// A `put` of a blob that holds this text always fails.
        fail_put_with: Mutex<Option<&'static str>>,
    }

    impl ScriptedStore {
        async fn script(&self) -> Result<(), BlobStoreError> {
            if self.hang.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            // The tests make the store calls one at a time.
            if self.fail_first.load(Ordering::SeqCst) > 0 {
                self.fail_first.fetch_sub(1, Ordering::SeqCst);
                return Err(BlobStoreError::Other(STORE_SECRET.into()));
            }
            Ok(())
        }
    }

    #[async_trait::async_trait]
    impl BlobStore for ScriptedStore {
        async fn put(&self, key: &BlobKey, bytes: &[u8]) -> Result<(), BlobStoreError> {
            self.puts.fetch_add(1, Ordering::SeqCst);
            self.script().await?;
            if self.deny_put.load(Ordering::SeqCst) {
                return Err(BlobStoreError::NotFound);
            }
            if let Some(marker) = *self.fail_put_with.lock().unwrap() {
                if bytes.windows(marker.len()).any(|w| w == marker.as_bytes()) {
                    return Err(BlobStoreError::Other(STORE_SECRET.into()));
                }
            }
            self.inner.put(key, bytes).await
        }

        async fn get(&self, key: &BlobKey) -> Result<Vec<u8>, BlobStoreError> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.script().await?;
            if self.lose.load(Ordering::SeqCst) {
                return Err(BlobStoreError::NotFound);
            }
            let mut bytes = self.inner.get(key).await?;
            if self.corrupt.load(Ordering::SeqCst) {
                bytes.push(b'!');
            }
            Ok(bytes)
        }
    }

    fn payload(data: impl Into<Vec<u8>>) -> Payload {
        Payload {
            metadata: [
                ("encoding".to_owned(), b"json/plain".to_vec()),
                ("x".to_owned(), b"y".to_vec()),
            ]
            .into(),
            data: data.into(),
            ..Default::default()
        }
    }

    /// A payload above the test threshold. Its data is a bare JSON string.
    fn big() -> Payload {
        payload(format!("\"{DATA_SECRET}{}\"", "a".repeat(100)))
    }

    fn reference_with(data: impl Into<Vec<u8>>) -> Payload {
        Payload {
            metadata: [(
                "encoding".to_owned(),
                b"binary/helikon-claim-check".to_vec(),
            )]
            .into(),
            data: data.into(),
            ..Default::default()
        }
    }

    fn reference_to(key: &BlobKey) -> Payload {
        reference_with(format!(r#"{{"v":1,"key":"{key}"}}"#))
    }

    fn is_reference(payload: &Payload) -> bool {
        payload.metadata["encoding"] == b"binary/helikon-claim-check"
    }

    fn codec(store: &Arc<ScriptedStore>) -> ClaimCheckCodec {
        ClaimCheckCodec::new(Arc::clone(store) as Arc<dyn BlobStore>).with_threshold(16)
    }

    async fn encode(
        c: &ClaimCheckCodec,
        p: Vec<Payload>,
    ) -> Result<Vec<Payload>, PayloadConversionError> {
        c.encode(&SerializationContextData::None, p).await
    }

    async fn decode(
        c: &ClaimCheckCodec,
        p: Vec<Payload>,
    ) -> Result<Vec<Payload>, PayloadConversionError> {
        c.decode(&SerializationContextData::None, p).await
    }

    fn claim_error(e: &PayloadConversionError) -> &ClaimCheckError {
        match e {
            PayloadConversionError::EncodingError(inner) => {
                inner.downcast_ref().expect("a ClaimCheckError")
            }
            other => panic!("not an encoding error: {other}"),
        }
    }

    fn puts(store: &ScriptedStore) -> u32 {
        store.puts.load(Ordering::SeqCst)
    }

    fn gets(store: &ScriptedStore) -> u32 {
        store.gets.load(Ordering::SeqCst)
    }

    /// Decode `reference`, which must fail, and return the error.
    async fn decode_error(c: &ClaimCheckCodec, reference: Payload) -> ClaimCheckError {
        let error = decode(c, vec![reference]).await.unwrap_err();
        claim_error(&error).clone()
    }

    #[tokio::test]
    async fn a_large_payload_becomes_a_reference_and_comes_back() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        let encoded = encode(&codec, vec![big()]).await.unwrap();
        assert!(is_reference(&encoded[0]));

        let body: serde_json::Value = serde_json::from_slice(&encoded[0].data).unwrap();
        let body = body.as_object().unwrap();
        assert_eq!(body.len(), 2);
        assert_eq!(body["v"], 1);
        let key: BlobKey = body["key"].as_str().unwrap().parse().unwrap();
        // `Payload::metadata` is a `HashMap`, so two encodings of one payload
        // can differ in their order. Read the blob that the codec stored.
        let blob = store.inner.get(&key).await.unwrap();
        assert_eq!(key, BlobKey::of(&blob));
        assert_eq!(Payload::decode(blob.as_slice()).unwrap(), big());

        assert_eq!(encoded[0].external_payloads.len(), 1);
        assert_eq!(
            encoded[0].external_payloads[0].size_bytes,
            blob.len() as i64
        );

        assert_eq!(decode(&codec, encoded).await.unwrap(), vec![big()]);
    }

    #[tokio::test]
    async fn the_threshold_is_inclusive() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store).with_threshold(32);

        let at = vec![payload(vec![b'a'; 32])];
        assert_eq!(encode(&codec, at.clone()).await.unwrap(), at);
        assert_eq!(puts(&store), 0);

        let above = vec![payload(vec![b'a'; 33])];
        assert!(is_reference(&encode(&codec, above).await.unwrap()[0]));
        assert_eq!(puts(&store), 1);
    }

    #[tokio::test]
    async fn read_only_writes_nothing_and_reads_a_reference() {
        let store = Arc::new(ScriptedStore::default());
        let writer = codec(&store);
        let reader = writer.clone().read_only();

        assert_eq!(encode(&reader, vec![big()]).await.unwrap(), vec![big()]);
        assert_eq!(puts(&store), 0);

        let encoded = encode(&writer, vec![big()]).await.unwrap();
        assert_eq!(decode(&reader, encoded).await.unwrap(), vec![big()]);
    }

    #[tokio::test]
    async fn decode_passes_a_plain_payload() {
        let store = Arc::new(ScriptedStore::default());
        for codec in [codec(&store), codec(&store).read_only()] {
            assert_eq!(decode(&codec, vec![big()]).await.unwrap(), vec![big()]);
        }
        assert_eq!(gets(&store), 0);
    }

    #[tokio::test]
    async fn a_mixed_list_keeps_its_order_and_its_length() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        let input = vec![payload("1"), big(), payload("2"), payload(vec![b'b'; 40])];

        let encoded = encode(&codec, input.clone()).await.unwrap();
        assert_eq!(
            encoded.iter().map(is_reference).collect::<Vec<_>>(),
            [false, true, false, true]
        );
        assert_eq!(decode(&codec, encoded).await.unwrap(), input);
    }

    #[tokio::test]
    async fn a_reference_is_not_wrapped_again() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store).with_threshold(0);
        let once = encode(&codec, vec![big()]).await.unwrap();
        assert_eq!(encode(&codec, once.clone()).await.unwrap(), once);
        assert_eq!(puts(&store), 1);
    }

    #[tokio::test]
    async fn an_empty_list_and_empty_data_pass() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store).with_threshold(0);
        assert_eq!(encode(&codec, vec![]).await.unwrap(), vec![]);
        let empty = vec![payload("")];
        assert_eq!(encode(&codec, empty.clone()).await.unwrap(), empty);
        assert_eq!(puts(&store), 0);
    }

    #[tokio::test]
    async fn a_changed_blob_is_an_integrity_error() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        let encoded = encode(&codec, vec![big()]).await.unwrap();
        store.corrupt.store(true, Ordering::SeqCst);

        let error = decode_error(&codec, encoded[0].clone()).await;
        assert!(!error.is_transient());
        assert!(error.to_string().contains("does not match its key"));
        assert_eq!(gets(&store), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_blob_gives_the_lifetime_message() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        let encoded = encode(&codec, vec![big()]).await.unwrap();
        store.lose.store(true, Ordering::SeqCst);

        let error = decode_error(&codec, encoded[0].clone()).await;
        assert!(!error.is_transient());
        assert!(error
            .to_string()
            .contains("store lifetime shorter than the Temporal retention"));
    }

    #[tokio::test]
    async fn an_unknown_version_gives_its_number() {
        let store = Arc::new(ScriptedStore::default());
        let key = BlobKey::of(b"abc");
        let reference = reference_with(format!(r#"{{"v":7,"key":"{key}"}}"#));

        let error = decode_error(&codec(&store), reference).await;
        assert!(!error.is_transient());
        assert!(error.to_string().contains("unknown version 7"));
        assert_eq!(gets(&store), 0);
    }

    #[tokio::test]
    async fn an_unknown_version_is_read_before_the_key() {
        let store = Arc::new(ScriptedStore::default());
        let reference = reference_with(r#"{"v":2,"key":{"not":"a string"}}"#);

        let error = decode_error(&codec(&store), reference).await;
        assert!(error.to_string().contains("unknown version 2"), "{error}");

        let reference = reference_with(r#"{"v":1,"key":{"not":"a string"}}"#);
        let error = decode_error(&codec(&store), reference).await;
        assert!(error.to_string().contains("the reference is not valid"));
        assert_eq!(gets(&store), 0);
    }

    /// Keeps each event as one line: level, target and fields.
    #[derive(Clone, Default)]
    struct Events(Arc<Mutex<Vec<String>>>);

    #[derive(Default)]
    struct Fields(Vec<String>);

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
            self.0.push(format!("{}={value:?}", field.name()));
        }
    }

    impl tracing::Subscriber for Events {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let metadata = event.metadata();
            let mut fields = Fields::default();
            event.record(&mut fields);
            self.0.lock().unwrap().push(format!(
                "{} {} {}",
                metadata.level(),
                metadata.target(),
                fields.0.join(" ")
            ));
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    impl Events {
        /// Capture the events of this thread while the guards live.
        fn capture() -> (Self, tracing::Dispatch, tracing::subscriber::DefaultGuard) {
            let events = Self::default();
            // With only one dispatcher, `tracing` asks the thread that reaches
            // a callsite first. A test thread with no subscriber then disables
            // the callsite for all threads. A second live dispatcher stops this.
            let second = tracing::Dispatch::new(events.clone());
            let guard = tracing::subscriber::set_default(events.clone());
            (events, second, guard)
        }

        /// Remove and return the lines of the claim-check target.
        fn take(&self) -> Vec<String> {
            let lines = std::mem::take(&mut *self.0.lock().unwrap());
            for line in &lines {
                assert!(
                    line.contains(" paigasus::runtime_temporal::claim_check "),
                    "{line}"
                );
            }
            lines
        }
    }

    /// The first word of each captured line.
    fn levels(lines: &[String]) -> Vec<&str> {
        lines
            .iter()
            .filter_map(|line| line.split(' ').next())
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_that_recovers_writes_no_error_line() {
        let (events, _second, _guard) = Events::capture();
        let store = Arc::new(ScriptedStore::default());
        store.fail_first.store(1, Ordering::SeqCst);

        encode(&codec(&store), vec![big()]).await.unwrap();

        assert_eq!(puts(&store), 2);
        let lines = events.take();
        assert_eq!(levels(&lines), ["WARN"], "{lines:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_store_error_goes_to_the_log_and_not_to_the_message() {
        let (events, _second, _guard) = Events::capture();
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        store.fail_first.store(99, Ordering::SeqCst);
        let key = BlobKey::of(b"abc");

        let error = decode_error(&codec, reference_to(&key)).await;
        assert!(!error.to_string().contains("STORE-SECRET"), "{error}");

        let lines = events.take();
        assert_eq!(levels(&lines), ["WARN", "WARN", "ERROR"], "{lines:?}");
        for line in lines {
            assert!(line.contains(STORE_SECRET), "{line}");
            assert!(line.contains("operation=get"), "{line}");
            assert!(line.contains(&format!("key={key}")), "{line}");
        }
    }

    #[tokio::test]
    async fn a_bad_blob_line_has_the_operation_and_the_key() {
        let (events, _second, _guard) = Events::capture();
        let store = Arc::new(ScriptedStore::default());
        store.corrupt.store(true, Ordering::SeqCst);

        codec(&store).verify_store().await.unwrap_err();

        let lines = events.take();
        assert_eq!(levels(&lines), ["ERROR"], "{lines:?}");
        let key = BlobKey::of(VERIFY_BLOB);
        assert!(lines[0].contains("operation=verify"), "{lines:?}");
        assert!(lines[0].contains(&format!("key={key}")), "{lines:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_put_that_returns_not_found_is_a_store_failure() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        store.deny_put.store(true, Ordering::SeqCst);

        let error = encode(&codec, vec![big()]).await.unwrap_err();
        let message = transient_error(&error);
        assert!(message.starts_with("claim check put failed"), "{message}");
        assert!(message.contains("the blob store returned an error"));
        assert_eq!(puts(&store), 3);

        let error = codec.verify_store().await.unwrap_err();
        assert!(error.is_transient(), "{error}");
        assert!(error
            .to_string()
            .contains("the blob store returned an error"));
        assert_eq!((puts(&store), gets(&store)), (6, 0));
    }

    #[tokio::test]
    async fn a_parse_failure_writes_one_error_line_without_the_data() {
        let (events, _second, _guard) = Events::capture();
        let store = Arc::new(ScriptedStore::default());

        for (body, cause) in [
            (format!("\"{DATA_SECRET}\""), "the reference is not valid"),
            (
                format!(r#"{{"v":9,"key":"{DATA_SECRET}"}}"#),
                "unknown version 9",
            ),
        ] {
            decode_error(&codec(&store), reference_with(body)).await;
            let lines = events.take();
            assert_eq!(levels(&lines), ["ERROR"], "{lines:?}");
            let line = &lines[0];
            assert!(line.contains("operation=parse"), "{line}");
            assert!(line.contains(cause), "{line}");
            assert!(!line.contains(DATA_SECRET), "{line}");
        }
    }

    #[tokio::test]
    async fn a_key_that_is_not_hex_is_a_parse_error() {
        let store = Arc::new(ScriptedStore::default());
        let reference = reference_with(r#"{"v":1,"key":"../../etc/passwd"}"#);

        let error = decode_error(&codec(&store), reference).await;
        assert!(error.to_string().starts_with("claim check parse failed"));
        assert!(!error.is_transient());
        assert_eq!(gets(&store), 0);
    }

    #[tokio::test]
    async fn a_blob_that_is_not_a_payload_is_an_error() {
        let store = Arc::new(ScriptedStore::default());
        let bytes = [0xff_u8; 40];
        let key = BlobKey::of(&bytes);
        store.inner.put(&key, &bytes).await.unwrap();

        let error = decode_error(&codec(&store), reference_to(&key)).await;
        assert!(!error.is_transient());
        assert!(error.to_string().contains("not a payload"));
    }

    #[tokio::test(start_paused = true)]
    async fn no_error_message_holds_the_payload_or_the_store_text() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        let reference = encode(&codec, vec![big()]).await.unwrap();
        let mut messages = Vec::new();

        store.fail_first.store(99, Ordering::SeqCst);
        messages.push(encode(&codec, vec![big()]).await.unwrap_err().to_string());
        messages.push(
            decode(&codec, reference.clone())
                .await
                .unwrap_err()
                .to_string(),
        );
        store.fail_first.store(0, Ordering::SeqCst);

        store.corrupt.store(true, Ordering::SeqCst);
        messages.push(
            decode(&codec, reference.clone())
                .await
                .unwrap_err()
                .to_string(),
        );
        store.corrupt.store(false, Ordering::SeqCst);

        store.lose.store(true, Ordering::SeqCst);
        messages.push(
            decode(&codec, reference.clone())
                .await
                .unwrap_err()
                .to_string(),
        );
        store.lose.store(false, Ordering::SeqCst);

        store.hang.store(true, Ordering::SeqCst);
        messages.push(encode(&codec, vec![big()]).await.unwrap_err().to_string());
        messages.push(decode(&codec, reference).await.unwrap_err().to_string());
        store.hang.store(false, Ordering::SeqCst);

        let mut blob = vec![0xff_u8; 40];
        blob.extend_from_slice(DATA_SECRET.as_bytes());
        let key = BlobKey::of(&blob);
        store.inner.put(&key, &blob).await.unwrap();
        let bad = reference_to(&key);
        messages.push(decode(&codec, vec![bad]).await.unwrap_err().to_string());

        // serde quotes a value of the wrong type in its error, so these two
        // fail the test if that error reaches the message.
        for body in [
            format!("\"{DATA_SECRET}\""),
            format!(r#"{{"v":"{DATA_SECRET}"}}"#),
            format!(r#"{{"v":9,"key":"{DATA_SECRET}"}}"#),
        ] {
            let bad = reference_with(body);
            messages.push(decode(&codec, vec![bad]).await.unwrap_err().to_string());
        }

        assert_eq!(messages.len(), 10);
        for message in messages {
            for secret in [DATA_SECRET, "STORE-SECRET", "/mnt/private"] {
                assert!(!message.contains(secret), "{message}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_failure_is_transient() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        store.fail_first.store(99, Ordering::SeqCst);

        let error = encode(&codec, vec![big()]).await.unwrap_err();
        let error = claim_error(&error);
        assert!(error.is_transient());
        assert!(error.to_string().starts_with("claim check put failed"));

        let error = decode_error(&codec, reference_to(&BlobKey::of(b"abc"))).await;
        assert!(error.is_transient());
        assert!(error.to_string().starts_with("claim check get failed"));
    }

    fn transient_error(error: &PayloadConversionError) -> String {
        let error = claim_error(error);
        assert!(error.is_transient(), "{error}");
        error.to_string()
    }

    #[tokio::test(start_paused = true)]
    async fn two_failures_and_then_a_success_is_a_success() {
        let store = Arc::new(ScriptedStore::default());
        store.fail_first.store(2, Ordering::SeqCst);
        let start = Instant::now();

        encode(&codec(&store), vec![big()]).await.unwrap();
        assert_eq!(puts(&store), 3);
        assert_eq!(start.elapsed(), Duration::from_millis(500));
    }

    #[tokio::test(start_paused = true)]
    async fn three_failures_are_a_transient_error() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        store.fail_first.store(99, Ordering::SeqCst);

        transient_error(&encode(&codec, vec![big()]).await.unwrap_err());
        assert_eq!(puts(&store), 3);

        let reference = reference_to(&BlobKey::of(b"abc"));
        transient_error(&decode(&codec, vec![reference]).await.unwrap_err());
        assert_eq!(gets(&store), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_blob_gets_three_attempts() {
        let store = Arc::new(ScriptedStore::default());
        store.lose.store(true, Ordering::SeqCst);

        let reference = reference_to(&BlobKey::of(b"abc"));
        let error = decode_error(&codec(&store), reference).await;
        assert!(error.to_string().contains("the blob is not in the store"));
        assert!(!error.is_transient());
        assert_eq!(gets(&store), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn an_integrity_error_gets_one_attempt() {
        let store = Arc::new(ScriptedStore::default());
        let codec = codec(&store);
        let encoded = encode(&codec, vec![big()]).await.unwrap();
        store.corrupt.store(true, Ordering::SeqCst);
        let start = Instant::now();

        decode_error(&codec, encoded[0].clone()).await;
        assert_eq!(gets(&store), 1);
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_that_hangs_ends_with_a_timeout() {
        let store = Arc::new(ScriptedStore::default());
        store.hang.store(true, Ordering::SeqCst);
        let start = Instant::now();

        let error = encode(&codec(&store), vec![big()]).await.unwrap_err();
        assert!(transient_error(&error).contains("did not answer in time"));
        assert_eq!(puts(&store), 3);
        assert_eq!(start.elapsed(), Duration::from_millis(6500));
    }

    #[tokio::test(start_paused = true)]
    async fn the_attempt_timeout_can_change() {
        let store = Arc::new(ScriptedStore::default());
        store.hang.store(true, Ordering::SeqCst);
        let codec = codec(&store).with_attempt_timeout(Duration::from_millis(100));
        let start = Instant::now();

        encode(&codec, vec![big()]).await.unwrap_err();
        assert_eq!(start.elapsed(), Duration::from_millis(800));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_put_in_a_list_returns_no_partial_list() {
        let store = Arc::new(ScriptedStore::default());
        *store.fail_put_with.lock().unwrap() = Some("SECOND");
        let second = payload(format!("\"SECOND{}\"", "b".repeat(100)));

        let result = encode(&codec(&store), vec![big(), second]).await;
        transient_error(&result.unwrap_err());
        // One put for the first payload, three for the second.
        assert_eq!(puts(&store), 4);
    }

    #[tokio::test]
    async fn verify_store_succeeds_also_in_read_only_mode() {
        let store = Arc::new(ScriptedStore::default());
        let writer = codec(&store);

        writer.verify_store().await.unwrap();
        assert_eq!((puts(&store), gets(&store)), (1, 1));

        writer.read_only().verify_store().await.unwrap();
        assert_eq!((puts(&store), gets(&store)), (2, 2));
    }

    #[tokio::test(start_paused = true)]
    async fn verify_store_fails_when_the_store_loses_the_blob() {
        let store = Arc::new(ScriptedStore::default());
        store.lose.store(true, Ordering::SeqCst);

        let error = codec(&store).verify_store().await.unwrap_err();
        assert!(error.to_string().starts_with("claim check verify failed"));
        assert!(!error.is_transient());
    }

    #[tokio::test]
    async fn verify_store_fails_when_the_store_changes_the_blob() {
        let store = Arc::new(ScriptedStore::default());
        store.corrupt.store(true, Ordering::SeqCst);

        let error = codec(&store).verify_store().await.unwrap_err();
        assert!(error.to_string().starts_with("claim check verify failed"));
        assert!(error.to_string().contains("does not match its key"));
        assert!(!error.is_transient());
    }

    #[tokio::test(start_paused = true)]
    async fn verify_store_reports_a_store_failure_as_transient() {
        let store = Arc::new(ScriptedStore::default());
        store.fail_first.store(99, Ordering::SeqCst);

        let error = codec(&store).verify_store().await.unwrap_err();
        assert!(error.is_transient());
        assert!(error.to_string().starts_with("claim check verify failed"));
    }

    #[tokio::test]
    async fn the_data_converter_uses_the_codec() {
        let store = Arc::new(ScriptedStore::default());
        let converter = codec(&store).into_data_converter();

        let encoded = converter
            .codec()
            .encode(&SerializationContextData::None, vec![big()])
            .await
            .unwrap();
        assert!(is_reference(&encoded[0]));
        assert_eq!(puts(&store), 1);
    }
}
