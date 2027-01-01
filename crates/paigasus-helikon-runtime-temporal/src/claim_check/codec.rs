//! The claim-check codec and its reference format.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use prost::Message as _;
use serde::Deserialize;
use temporalio_common::data_converters::{
    PayloadCodec, PayloadConversionError, SerializationContextData,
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

/// The body of a reference payload.
#[derive(Deserialize)]
struct Reference {
    v: u64,
    // The default lets a later version with no `key` report its number.
    #[serde(default)]
    key: String,
}

/// A [`PayloadCodec`] that moves a large payload to a [`BlobStore`].
///
/// The payload that stays is a small reference with the hash of the blob. The
/// decode reads the blob and checks its hash.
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

    async fn encode_one(&self, payload: Payload) -> Result<Payload, ClaimCheckError> {
        if self.read_only || payload.data.len() <= self.threshold || is_reference(&payload) {
            return Ok(payload);
        }
        let blob = payload.encode_to_vec();
        let key = BlobKey::of(&blob);
        self.put_blob(&key, &blob).await?;
        Ok(reference(&key, blob.len()))
    }

    async fn decode_one(&self, payload: Payload) -> Result<Payload, ClaimCheckError> {
        if !is_reference(&payload) {
            return Ok(payload);
        }
        let key = parse_reference(&payload.data)?;
        let blob = self.get_blob(&key).await?;
        let failed = |cause| {
            let error = ClaimCheckError::new(Operation::Get, Some(key.clone()), cause);
            tracing::error!(
                target: "paigasus::runtime_temporal::claim_check",
                %error,
                "the blob store returned a bad blob"
            );
            error
        };
        if BlobKey::of(&blob) != key {
            return Err(failed(Cause::Integrity));
        }
        // The decode error can quote the blob, so it is dropped.
        Payload::decode(blob.as_slice()).map_err(|_| failed(Cause::BadBlob))
    }

    async fn put_blob(&self, key: &BlobKey, blob: &[u8]) -> Result<(), ClaimCheckError> {
        self.store
            .put(key, blob)
            .await
            .map_err(|error| store_failure(Operation::Put, key, &error, Cause::Store))
    }

    async fn get_blob(&self, key: &BlobKey) -> Result<Vec<u8>, ClaimCheckError> {
        self.store.get(key).await.map_err(|error| {
            let cause = match error {
                BlobStoreError::NotFound => Cause::Missing,
                BlobStoreError::Other(_) => Cause::Store,
            };
            store_failure(Operation::Get, key, &error, cause)
        })
    }
}

/// Log the store error, which must not leave the process, and return ours.
fn store_failure(
    operation: Operation,
    key: &BlobKey,
    error: &BlobStoreError,
    cause: Cause,
) -> ClaimCheckError {
    tracing::error!(
        target: "paigasus::runtime_temporal::claim_check",
        %operation,
        %key,
        %error,
        "the blob store call failed"
    );
    ClaimCheckError::new(operation, Some(key.clone()), cause)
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
    let failed = |cause| ClaimCheckError::new(Operation::Parse, None, cause);
    // The JSON error can quote the data, so it is dropped.
    let reference: Reference =
        serde_json::from_slice(data).map_err(|_| failed(Cause::BadReference))?;
    if reference.v != REFERENCE_VERSION {
        return Err(failed(Cause::UnknownVersion(reference.v)));
    }
    reference
        .key
        .parse()
        .map_err(|_| failed(Cause::BadReference))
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

    #[tokio::test]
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

    #[tokio::test]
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
        messages.push(decode(&codec, reference).await.unwrap_err().to_string());

        // serde quotes a value of the wrong type in its error, so these two
        // fail the test if that error reaches the message.
        for body in [
            format!("\"{DATA_SECRET}\""),
            format!(r#"{{"v":"{DATA_SECRET}"}}"#),
        ] {
            let bad = reference_with(body);
            messages.push(decode(&codec, vec![bad]).await.unwrap_err().to_string());
        }

        assert_eq!(messages.len(), 6);
        for message in messages {
            for secret in [DATA_SECRET, "STORE-SECRET", "/mnt/private"] {
                assert!(!message.contains(secret), "{message}");
            }
        }
    }

    #[tokio::test]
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
}
