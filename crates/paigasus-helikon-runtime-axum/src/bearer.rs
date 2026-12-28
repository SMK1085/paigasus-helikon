//! A ready [`AuthLayer`](crate::AuthLayer) that accepts one bearer value.
//!
//! This file has no web framework type. The copies in
//! `paigasus-helikon-runtime-axum` and `paigasus-helikon-runtime-actix` are
//! byte-identical, and the internal conformance suite fails if they differ. The
//! `AuthLayer` implementation is in `auth.rs` of each crate.

use std::{
    ffi::OsString,
    fmt, io,
    path::{Path, PathBuf},
};

use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use thiserror::Error;

/// The message of each rejection. It is the same for a missing, a malformed and
/// a wrong value, so an answer does not tell a caller which one it sent.
pub(crate) const REJECTION_MESSAGE: &str = "missing or invalid bearer credential";

/// A value with fewer characters gives a warning. 16 characters can hold 64 random
/// bits in hexadecimal form.
const VERY_SHORT: usize = 16;

/// An [`AuthLayer`](crate::AuthLayer) that accepts one bearer value.
///
/// A request must have exactly one `Authorization: Bearer <value>` header with
/// the configured value. Each other request gets `401 Unauthorized`.
///
/// ```ignore
/// let auth = BearerAuth::from_file("/run/secrets/agent-bearer")?;
/// // or: BearerAuth::from_env("AGENT_BEARER")?
/// let server = AgentServer::<()>::builder()
///     .with_default_context()
///     .auth(Arc::new(auth))
///     .agent(Arc::new(my_agent))
///     .build()?;
/// ```
///
/// # Start errors
///
/// A constructor never gives a layer that accepts each request. A missing file,
/// an unset variable and an empty value are errors. Return the error from
/// `main`; do not start the server without the layer.
///
/// # The value
///
/// The constructors remove ASCII whitespace at the start and at the end, because
/// a secret file often ends with a newline. The rest must be visible ASCII
/// characters with no space. Give the value alone, without the word `Bearer`.
///
/// A value with fewer than 16 characters is accepted, but the constructor logs a
/// warning. Install the `tracing` subscriber before you make the layer.
///
/// The layer reads the value one time. Restart the server after a change.
///
/// The layer keeps only a SHA-256 digest of the value and compares digests in
/// constant time. The value is in no log line, no error and no `Debug` output.
///
/// # No principal
///
/// All callers share one value, so the layer cannot tell two callers apart. It
/// inserts no [`Principal`](crate::Principal). A request with `X-Session-Id` thus
/// gets `403 Forbidden`, unless the server is built with
/// [`allow_unbound_sessions`](crate::AgentServerBuilder::allow_unbound_sessions).
#[derive(Clone)]
pub struct BearerAuth {
    digest: [u8; 32],
}

impl BearerAuth {
    /// Make a layer from a value that the program already has.
    ///
    /// Prefer [`from_file`](Self::from_file) or [`from_env`](Self::from_env). Do
    /// not write the value into the source code.
    ///
    /// # Errors
    ///
    /// [`BearerAuthError::Empty`] or [`BearerAuthError::InvalidCharacter`].
    pub fn new(value: impl AsRef<[u8]>) -> Result<Self, BearerAuthError> {
        Self::parse(value.as_ref(), || "the given value".to_owned())
    }

    /// Read the value from a file, for example a mounted secret.
    ///
    /// # Errors
    ///
    /// [`BearerAuthError::ReadFile`] if the file cannot be read,
    /// [`BearerAuthError::Empty`] if it holds only whitespace, and
    /// [`BearerAuthError::InvalidCharacter`].
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, BearerAuthError> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(|source| BearerAuthError::ReadFile {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&bytes, || format!("file {}", path.display()))
    }

    /// Read the value from the environment variable `name`.
    ///
    /// # Errors
    ///
    /// [`BearerAuthError::MissingVariable`] if the variable is not set,
    /// [`BearerAuthError::Empty`] if it holds only whitespace, and
    /// [`BearerAuthError::InvalidCharacter`].
    pub fn from_env(name: &str) -> Result<Self, BearerAuthError> {
        Self::from_variable(name, std::env::var_os(name))
    }

    fn from_variable(name: &str, value: Option<OsString>) -> Result<Self, BearerAuthError> {
        let value = value.ok_or_else(|| BearerAuthError::MissingVariable {
            name: name.to_owned(),
        })?;
        Self::parse(value.as_encoded_bytes(), || {
            format!("environment variable {name}")
        })
    }

    fn parse(raw: &[u8], origin: impl FnOnce() -> String) -> Result<Self, BearerAuthError> {
        let value = raw.trim_ascii();
        if value.is_empty() {
            return Err(BearerAuthError::Empty { origin: origin() });
        }
        if !value.iter().all(u8::is_ascii_graphic) {
            return Err(BearerAuthError::InvalidCharacter { origin: origin() });
        }
        if value.len() < VERY_SHORT {
            crate::auth::warn_very_short_bearer_value();
        }
        Ok(Self {
            digest: Sha256::digest(value).into(),
        })
    }

    /// Check all `Authorization` header values of one request.
    pub(crate) fn accepts<'a>(&self, headers: impl IntoIterator<Item = &'a [u8]>) -> bool {
        let mut headers = headers.into_iter();
        // Two headers are ambiguous: a proxy in front could check the other one.
        let (Some(header), None) = (headers.next(), headers.next()) else {
            return false;
        };
        let Some(space) = header.iter().position(|b| *b == b' ') else {
            return false;
        };
        let (scheme, value) = header.split_at(space);
        if !scheme.eq_ignore_ascii_case(b"bearer") {
            return false;
        }
        let presented: [u8; 32] = Sha256::digest(value.trim_ascii()).into();
        self.digest.ct_eq(&presented).into()
    }
}

impl fmt::Debug for BearerAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerAuth(<redacted>)")
    }
}

/// A [`BearerAuth`] could not be made. No variant holds the bearer value.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum BearerAuthError {
    /// The file could not be read.
    #[error("cannot read the bearer value from file {}", path.display())]
    ReadFile {
        /// The path of the file.
        path: PathBuf,
        /// The cause.
        source: io::Error,
    },
    /// The environment variable is not set.
    #[error("environment variable {name} with the bearer value is not set")]
    MissingVariable {
        /// The name of the variable.
        name: String,
    },
    /// The value is empty or holds only whitespace.
    #[error("the bearer value is empty: {origin}")]
    Empty {
        /// Where the value came from.
        origin: String,
    },
    /// The value holds a space, a control character or a non-ASCII character.
    #[error(
        "the bearer value must be visible ASCII characters with no space, \
         and without the word `Bearer`: {origin}"
    )]
    InvalidCharacter {
        /// Where the value came from.
        origin: String,
    },
}

#[cfg(test)]
mod tests {
    use super::{BearerAuth, BearerAuthError};

    const VALUE: &str = "s3cr3t-bearer-value";

    fn accepts(auth: &BearerAuth, headers: &[&str]) -> bool {
        auth.accepts(headers.iter().map(|h| h.as_bytes()))
    }

    #[test]
    fn accepts_only_one_header_with_the_value() {
        let auth = BearerAuth::new(VALUE).unwrap();
        assert!(accepts(&auth, &["Bearer s3cr3t-bearer-value"]));
        assert!(accepts(&auth, &["bearer s3cr3t-bearer-value"]));
        assert!(accepts(&auth, &["BEARER  s3cr3t-bearer-value"]));

        for refused in [
            &[][..],
            &[""],
            &["Bearer"],
            &["Bearer "],
            &["s3cr3t-bearer-value"],
            &["Basic s3cr3t-bearer-value"],
            &["Bearer s3cr3t-bearer-valu"],
            &["Bearer s3cr3t-bearer-value2"],
            &["Bearer S3CR3T-BEARER-VALUE"],
            &["Bearer s3cr3t-bearer-value, Bearer x"],
            &["Bearer s3cr3t-bearer-value", "Bearer s3cr3t-bearer-value"],
            &["Bearer x", "Bearer s3cr3t-bearer-value"],
        ] {
            assert!(!accepts(&auth, refused), "must refuse {refused:?}");
        }
    }

    #[test]
    fn whitespace_around_the_value_is_removed() {
        let auth = BearerAuth::new(" s3cr3t-bearer-value\r\n").unwrap();
        assert!(accepts(&auth, &["Bearer s3cr3t-bearer-value"]));
    }

    #[test]
    fn an_empty_value_is_an_error() {
        for empty in ["", " ", "\n", "\r\n\t "] {
            let err = BearerAuth::new(empty).unwrap_err();
            assert!(matches!(err, BearerAuthError::Empty { .. }), "{err}");
        }
    }

    #[test]
    fn a_missing_or_empty_variable_is_an_error() {
        let err = BearerAuth::from_env("PAIGASUS_HELIKON_TEST_UNSET_VARIABLE").unwrap_err();
        assert!(
            matches!(&err, BearerAuthError::MissingVariable { name }
                if name == "PAIGASUS_HELIKON_TEST_UNSET_VARIABLE"),
            "{err}"
        );
        let err = BearerAuth::from_variable("X", Some("".into())).unwrap_err();
        assert!(matches!(err, BearerAuthError::Empty { .. }), "{err}");
    }

    /// Cargo sets `CARGO_PKG_NAME` for a test, so the test changes no variable.
    #[test]
    fn a_set_variable_gives_the_value() {
        let expected = std::env::var("CARGO_PKG_NAME").unwrap();
        let auth = BearerAuth::from_env("CARGO_PKG_NAME").unwrap();
        assert!(accepts(&auth, &[&format!("Bearer {expected}")]));
    }

    #[test]
    fn a_file_gives_the_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bearer");

        let err = BearerAuth::from_file(&path).unwrap_err();
        assert!(matches!(err, BearerAuthError::ReadFile { .. }), "{err}");

        std::fs::write(&path, "\n").unwrap();
        let err = BearerAuth::from_file(&path).unwrap_err();
        assert!(matches!(err, BearerAuthError::Empty { .. }), "{err}");

        std::fs::write(&path, format!("{VALUE}\n")).unwrap();
        let auth = BearerAuth::from_file(&path).unwrap();
        assert!(accepts(&auth, &["Bearer s3cr3t-bearer-value"]));
    }

    #[test]
    fn no_output_holds_the_value() {
        let auth = BearerAuth::new(VALUE).unwrap();
        assert_eq!(format!("{auth:?}"), "BearerAuth(<redacted>)");
        assert_eq!(format!("{auth:#?}"), "BearerAuth(<redacted>)");

        for bad in ["Bearer s3cr3t", "s3cr3t\u{e9}", "s3cr3t\nsecond"] {
            let err = BearerAuth::from_variable("X", Some(bad.into())).unwrap_err();
            assert!(
                matches!(err, BearerAuthError::InvalidCharacter { .. }),
                "{err}"
            );
            assert!(!format!("{err} {err:?}").contains("s3cr3t"));
        }
    }
}
