//! The blob store trait, its key and the in-memory store.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};

/// The number of characters of a [`BlobKey`].
const KEY_LEN: usize = 64;

/// The key of a blob: the SHA-256 of its bytes, as 64 lowercase hex characters.
///
/// The only public constructor is [`FromStr`](std::str::FromStr), so a store
/// never gets a key that is not 64 hex characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlobKey(String);

impl BlobKey {
    /// The 64 lowercase hex characters of the key.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The key of `bytes`.
    pub(crate) fn of(bytes: &[u8]) -> Self {
        let mut hex = String::with_capacity(KEY_LEN);
        for byte in Sha256::digest(bytes) {
            // A write to a `String` cannot fail.
            let _ = write!(hex, "{byte:02x}");
        }
        Self(hex)
    }
}

impl std::str::FromStr for BlobKey {
    type Err = InvalidBlobKey;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let is_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if text.len() == KEY_LEN && text.bytes().all(is_hex) {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidBlobKey)
        }
    }
}

impl std::fmt::Display for BlobKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The text is not a [`BlobKey`]. The message holds no part of the text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a blob key must be 64 lowercase hex characters")]
pub struct InvalidBlobKey;

/// A failure of a [`BlobStore`] call.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BlobStoreError {
    /// The store has no blob with this key.
    #[error("the store has no blob with this key")]
    NotFound,
    /// Each other failure.
    #[error("blob store failure: {0}")]
    Other(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// A store of blobs, addressed by the hash of their bytes.
///
/// Each client and each worker must see the same blobs.
#[async_trait::async_trait]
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

/// A [`BlobStore`] in memory, for tests and for one process.
///
/// It does not work between two processes: each process has its own map. It
/// also never removes a blob.
#[derive(Default)]
pub struct MemoryBlobStore {
    blobs: Mutex<HashMap<BlobKey, Vec<u8>>>,
}

impl MemoryBlobStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Shows only the number of blobs, because a blob holds payload bytes.
impl std::fmt::Debug for MemoryBlobStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let blobs = self.blobs.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("MemoryBlobStore")
            .field("blobs", &blobs.len())
            .finish()
    }
}

#[async_trait::async_trait]
impl BlobStore for MemoryBlobStore {
    async fn put(&self, key: &BlobKey, bytes: &[u8]) -> Result<(), BlobStoreError> {
        // One `insert` cannot leave the map half-written, so a poisoned lock is safe to use.
        self.blobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), bytes.to_vec());
        Ok(())
    }

    async fn get(&self, key: &BlobKey) -> Result<Vec<u8>, BlobStoreError> {
        self.blobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
            .ok_or(BlobStoreError::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            "",
            &good[..63],
            &format!("{good}0"),
            &good.to_uppercase(),
            &format!("../{}", &good[3..]),
            &format!("{}/{}", &good[..31], &good[32..]),
            &format!("{}g", &good[..63]),
        ] {
            assert_eq!(bad.parse::<BlobKey>(), Err(InvalidBlobKey), "{bad}");
        }
    }

    #[tokio::test]
    async fn the_memory_store_returns_what_it_got() {
        let store = MemoryBlobStore::new();
        let key = BlobKey::of(b"abc");
        assert!(matches!(
            store.get(&key).await,
            Err(BlobStoreError::NotFound)
        ));
        store.put(&key, b"abc").await.unwrap();
        store.put(&key, b"abc").await.unwrap();
        assert_eq!(store.get(&key).await.unwrap(), b"abc");
    }

    #[tokio::test]
    async fn the_debug_output_holds_no_blob_bytes() {
        let store = MemoryBlobStore::new();
        let bytes = b"SECRET-MARKER";
        store.put(&BlobKey::of(bytes), bytes).await.unwrap();
        let text = format!("{store:?}");
        assert!(!text.contains("SECRET-MARKER"), "{text}");
        // The derived form shows the bytes as numbers, so compare the full text.
        assert_eq!(text, "MemoryBlobStore { blobs: 1 }");
    }
}
