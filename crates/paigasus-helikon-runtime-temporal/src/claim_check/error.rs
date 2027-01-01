//! The error of the claim-check codec.
//!
//! The text of this error can go into the Temporal history. It thus holds no
//! payload bytes and no text of a store error.

use super::BlobKey;

/// What the codec did when the error happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Operation {
    #[error("put")]
    Put,
    #[error("get")]
    Get,
    #[error("verify")]
    Verify,
    #[error("parse")]
    Parse,
}

/// Why the operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Cause {
    #[error("the blob store returned an error")]
    Store,
    #[error("the blob store did not answer in time")]
    Timeout,
    #[error(
        "the blob is not in the store; the usual cause is a store lifetime shorter \
         than the Temporal retention, or a process that uses a different store"
    )]
    Missing,
    #[error("the content of the blob does not match its key")]
    Integrity,
    #[error("the reference is not valid")]
    BadReference,
    #[error("the reference has the unknown version {0}")]
    UnknownVersion(u64),
    #[error("the blob is not a payload")]
    BadBlob,
}

/// The error inside the `PayloadConversionError::EncodingError` that the
/// [`ClaimCheckCodec`](super::ClaimCheckCodec) returns.
///
/// The message holds the operation, the key if one is known, and a fixed text.
/// It has no source error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "claim check {operation} failed{}: {cause}",
    .key.as_ref().map(|key| format!(" for blob {key}")).unwrap_or_default()
)]
pub struct ClaimCheckError {
    operation: Operation,
    key: Option<BlobKey>,
    cause: Cause,
}

impl ClaimCheckError {
    pub(crate) fn new(operation: Operation, key: Option<BlobKey>, cause: Cause) -> Self {
        Self {
            operation,
            key,
            cause,
        }
    }

    /// `true` for a store failure that can go away: an error of a store call, a
    /// timeout of a store call, and a `NotFound` answer to a write.
    ///
    /// `false` for a blob that a read does not find after the 3 attempts, for an
    /// integrity error, and for a reference that the codec cannot parse.
    pub fn is_transient(&self) -> bool {
        matches!(self.cause, Cause::Store | Cause::Timeout)
    }
}

/// `true` if `err`, or one of its sources, is a [`ClaimCheckError`] that
/// [is transient](ClaimCheckError::is_transient).
pub(crate) fn has_transient_store_error(err: &(dyn std::error::Error + 'static)) -> bool {
    std::iter::successors(Some(err), |e| e.source()).any(|e| {
        e.downcast_ref::<ClaimCheckError>()
            .is_some_and(ClaimCheckError::is_transient)
    })
}

#[cfg(test)]
mod tests {
    use temporalio_client::errors::WorkflowGetResultError;
    use temporalio_common::data_converters::PayloadConversionError;

    use super::*;

    #[test]
    fn the_texts_are_exact() {
        let key = BlobKey::of(b"abc");
        let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        for (cause, text) in [
            (Cause::Store, "the blob store returned an error"),
            (Cause::Timeout, "the blob store did not answer in time"),
            (
                Cause::Missing,
                "the blob is not in the store; the usual cause is a store lifetime shorter than \
                 the Temporal retention, or a process that uses a different store",
            ),
            (
                Cause::Integrity,
                "the content of the blob does not match its key",
            ),
            (Cause::BadReference, "the reference is not valid"),
            (
                Cause::UnknownVersion(7),
                "the reference has the unknown version 7",
            ),
            (Cause::BadBlob, "the blob is not a payload"),
        ] {
            let with_key = ClaimCheckError::new(Operation::Get, Some(key.clone()), cause);
            assert_eq!(
                with_key.to_string(),
                format!("claim check get failed for blob {hex}: {text}")
            );
            let without_key = ClaimCheckError::new(Operation::Parse, None, cause);
            assert_eq!(
                without_key.to_string(),
                format!("claim check parse failed: {text}")
            );
        }
        for (operation, name) in [(Operation::Put, "put"), (Operation::Verify, "verify")] {
            let error = ClaimCheckError::new(operation, None, Cause::Store);
            assert_eq!(
                error.to_string(),
                format!("claim check {name} failed: the blob store returned an error")
            );
        }
    }

    #[test]
    fn the_source_chain_is_searched() {
        let transient = ClaimCheckError::new(Operation::Get, None, Cause::Store);
        let permanent = ClaimCheckError::new(Operation::Get, None, Cause::Integrity);
        let wrap = |e: ClaimCheckError| PayloadConversionError::EncodingError(Box::new(e));
        assert!(has_transient_store_error(&wrap(transient.clone())));
        assert!(has_transient_store_error(
            &WorkflowGetResultError::PayloadConversion(wrap(transient))
        ));
        assert!(!has_transient_store_error(&wrap(permanent)));
        assert!(!has_transient_store_error(
            &PayloadConversionError::WrongEncoding
        ));
    }
}
