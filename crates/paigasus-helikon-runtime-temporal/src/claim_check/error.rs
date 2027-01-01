//! The error of the claim-check codec.
//!
//! The text of this error can go into the Temporal history. It thus holds no
//! payload bytes and no text of a store error.

use std::fmt;

use super::BlobKey;

/// What the codec did when the error happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Put,
    Get,
    Verify,
    Parse,
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Put => "put",
            Self::Get => "get",
            Self::Verify => "verify",
            Self::Parse => "parse",
        })
    }
}

/// Why the operation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cause {
    Store,
    Timeout,
    Missing,
    Integrity,
    BadReference,
    UnknownVersion(u64),
    BadBlob,
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            Self::Store => "the blob store returned an error",
            Self::Timeout => "the blob store did not answer in time",
            Self::Missing => {
                "the blob is not in the store; the usual cause is a store lifetime shorter \
                 than the Temporal retention, or a process that uses a different store"
            }
            Self::Integrity => "the content of the blob does not match its key",
            Self::BadReference => "the reference is not valid",
            Self::UnknownVersion(version) => {
                return write!(f, "the reference has the unknown version {version}");
            }
            Self::BadBlob => "the blob is not a payload",
        };
        f.write_str(text)
    }
}

/// The error inside the `PayloadConversionError::EncodingError` that the
/// [`ClaimCheckCodec`](super::ClaimCheckCodec) returns.
///
/// The message holds the operation, the key if one is known, and a fixed text.
/// It has no source error.
#[derive(Debug, Clone, PartialEq, Eq)]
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

impl fmt::Display for ClaimCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "claim check {} failed", self.operation)?;
        if let Some(key) = &self.key {
            write!(f, " for blob {key}")?;
        }
        write!(f, ": {}", self.cause)
    }
}

impl std::error::Error for ClaimCheckError {}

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
