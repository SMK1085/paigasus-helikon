//! The claim check: a large payload goes to a blob store, and the Temporal
//! history holds only a small reference to it.

mod fs_store;
mod store;

pub use fs_store::FsBlobStore;
pub use store::{BlobKey, BlobStore, BlobStoreError, InvalidBlobKey, MemoryBlobStore};
