//! The claim check: a large payload goes to a blob store, and the Temporal
//! history holds only a small reference to it.

mod store;

pub use store::{BlobKey, BlobStore, BlobStoreError, InvalidBlobKey, MemoryBlobStore};
