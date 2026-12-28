//! Authentication middleware trait for the axum runtime server.
//!
//! The [`AuthLayer`] trait is the single extension point for request authentication.
//! The server calls [`AuthLayer::authenticate`] before dispatching any request to an
//! agent handler. Implementations decide whether a request is allowed and, on success,
//! may attach identity information to [`axum::http::request::Parts::extensions`] for
//! downstream use.

use async_trait::async_trait;
use axum::http::{
    header::{Entry, AUTHORIZATION},
    StatusCode,
};

use crate::{
    bearer::{BearerAuth, REJECTION_MESSAGE},
    error::AuthRejection,
};

/// Middleware hook called by the server on every inbound request before routing.
///
/// Implement this trait to plug in any authentication scheme — API keys, JWTs,
/// mutual TLS, etc. — without touching the agent or transport code.
///
/// # Identity handoff
///
/// On a successful authentication the implementation **may** insert an opaque
/// identity value into `parts.extensions`:
///
/// ```ignore
/// parts.extensions.insert(MyIdentity { user_id: ... });
/// ```
///
/// The server's [`ContextProvider`](crate::ContextProvider) receives the same
/// `&Parts` when it builds the context value for a run, so identity values placed
/// here are available to context-building logic and, through the context, to agent
/// handlers. This is the documented auth→context bridge.
///
/// One extension type is **not** opaque to the server: [`Principal`]. Insert it
/// to name the authenticated caller, and the server scopes every session that
/// caller reaches to that name:
///
/// ```ignore
/// parts.extensions.insert(Principal(user_id));
/// ```
///
/// Without it, a request carrying `X-Session-Id` is refused with `403 Forbidden`
/// — see
/// [`AgentServerBuilder::require_principal`](crate::AgentServerBuilder::require_principal).
///
/// On failure the implementation returns an [`AuthRejection`] carrying the HTTP
/// status code (typically `401 Unauthorized` or `403 Forbidden`) and a
/// human-readable message. The server converts this into a JSON error response
/// and does **not** forward the request to any handler.
///
/// # Thread safety
///
/// Implementations must be `Send + Sync` because the server holds a single
/// shared instance behind an `Arc` and calls `authenticate` concurrently from
/// multiple Tokio tasks.
#[async_trait]
pub trait AuthLayer: Send + Sync {
    /// Inspect and optionally mutate the request `parts` to authenticate the
    /// caller.
    ///
    /// - Return `Ok(())` to allow the request to proceed. Optionally insert an
    ///   identity value into `parts.extensions` for downstream consumers.
    /// - Return `Err(`[`AuthRejection`]`)` to reject the request. The server
    ///   will respond with the status code and message from the rejection.
    async fn authenticate(
        &self,
        parts: &mut axum::http::request::Parts,
    ) -> Result<(), AuthRejection>;

    /// The `WWW-Authenticate` value that the server adds to a `401` answer of
    /// this layer, for example `Bearer`. The default is no header.
    fn challenge(&self) -> Option<&'static str> {
        None
    }
}

#[async_trait]
impl AuthLayer for BearerAuth {
    fn challenge(&self) -> Option<&'static str> {
        Some("Bearer")
    }

    async fn authenticate(
        &self,
        parts: &mut axum::http::request::Parts,
    ) -> Result<(), AuthRejection> {
        // The `Debug` output of the headers must not hold the value either: the
        // parts go to the `ContextProvider` after this layer.
        if let Entry::Occupied(mut values) = parts.headers.entry(AUTHORIZATION) {
            for value in values.iter_mut() {
                value.set_sensitive(true);
            }
        }
        let values = parts.headers.get_all(AUTHORIZATION);
        if self.accepts(values.iter().map(|v| v.as_bytes())) {
            Ok(())
        } else {
            Err(AuthRejection {
                status: StatusCode::UNAUTHORIZED,
                message: REJECTION_MESSAGE.to_owned(),
            })
        }
    }
}

/// The one warning of [`BearerAuth`] for a very short value. It is here and not in
/// `bearer.rs`, because the `tracing` target names the crate.
pub(crate) fn warn_very_short_bearer_value() {
    tracing::warn!(
        target: "paigasus::runtime_axum::auth",
        "the bearer value is very short, so a caller can guess it; use a long random value"
    );
}

/// A stable identity for the authenticated caller.
///
/// An [`AuthLayer`] establishes it by inserting the value into the request's
/// extensions. The server then scopes every session the caller reaches to that
/// identity, so two callers can no longer collide on one `X-Session-Id`
/// (CWE-639).
///
/// A server built with an [`AuthLayer`] but whose layer never inserts a
/// `Principal` refuses any request carrying `X-Session-Id` with `403 Forbidden`
/// — see [`AgentServerBuilder::require_principal`](crate::AgentServerBuilder::require_principal).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Principal(pub String);

#[cfg(test)]
mod tests {
    use axum::http::{HeaderValue, Request, StatusCode};

    use crate::error::AuthRejection;

    use super::AuthLayer;

    /// A minimal identity value an auth impl may insert into `parts.extensions`.
    #[derive(Clone)]
    struct Identity(String);

    /// Mock auth layer used by the test suite only.
    struct MockAuthLayer;

    #[async_trait::async_trait]
    impl AuthLayer for MockAuthLayer {
        async fn authenticate(
            &self,
            parts: &mut axum::http::request::Parts,
        ) -> Result<(), AuthRejection> {
            match parts.headers.get("authorization") {
                None => Err(AuthRejection {
                    status: StatusCode::UNAUTHORIZED,
                    message: "missing authorization header".into(),
                }),
                Some(value) => {
                    let token = value.to_str().unwrap_or("").to_owned();
                    parts.extensions.insert(Identity(token));
                    Ok(())
                }
            }
        }
    }

    fn make_parts(auth_value: Option<&str>) -> axum::http::request::Parts {
        let mut builder = Request::builder();
        if let Some(v) = auth_value {
            builder = builder.header("authorization", HeaderValue::from_str(v).unwrap());
        }
        let (parts, _body) = builder.body(()).unwrap().into_parts();
        parts
    }

    #[tokio::test]
    async fn reject_when_header_missing() {
        let layer = MockAuthLayer;
        let mut parts = make_parts(None);
        let err = layer.authenticate(&mut parts).await.unwrap_err();
        assert_eq!(err.status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn inserts_identity_on_success() {
        let layer = MockAuthLayer;
        let mut parts = make_parts(Some("Bearer tok123"));
        layer.authenticate(&mut parts).await.unwrap();
        let identity = parts.extensions.get::<Identity>().unwrap();
        assert_eq!(identity.0, "Bearer tok123");
    }
}
