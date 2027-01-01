//! The claim check: a large payload goes to a blob store, and the Temporal
//! history holds only a small reference to it.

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
