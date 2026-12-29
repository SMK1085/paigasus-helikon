//! Framework markers: the values that name Paigasus Helikon on the wire.
//!
//! **These markers are hints for tools, not proof.** Any server or client can send the
//! same values, and an app can turn them off. Do not use a marker for a permission, a
//! limit or a routing decision.
//!
//! The markers are on by default, but the AG-UI marker route is on by default only for a
//! server that Helikon starts. [`disable`] is the one switch that turns all markers off
//! for the process. Call it first, before you build models, servers and routers, because
//! the markers read it at different times:
//!
//! | Marker | Reads the switch |
//! | --- | --- |
//! | `User-Agent` of a provider | when you build the model |
//! | AG-UI marker route | when you build the router |
//! | OpenAPI field, A2A card entry | at each request |
//! | OpenTelemetry scope (facade) | when you call `otel::tracer` or `otel::instrumentation_scope` |
//!
//! An HTTP proxy between a provider and its API also gets the `User-Agent`, on the
//! `CONNECT` request.
//!
//! A marker holds only the framework name and a version. It holds no agent name, no host
//! name and no data of the app. The version is [`VERSION`], the version of
//! `paigasus-helikon-core`, not the version of the facade crate. The one exception is the
//! OpenTelemetry scope, which the facade sets with its own version.

use std::sync::atomic::{AtomicBool, Ordering};

/// The version in each marker: the version of `paigasus-helikon-core`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The fixed path of the marker document of the AG-UI server.
pub const DOCUMENT_PATH: &str = "/.well-known/paigasus-helikon.json";

/// The extension field in the `info` object of an OpenAPI document. Its value is
/// [`VERSION`].
pub const OPENAPI_VERSION_FIELD: &str = "x-paigasus-helikon-version";

/// The URI of the entry in `capabilities.extensions` of an A2A agent card.
pub const A2A_EXTENSION_URI: &str = "https://paigasus.io/extensions/helikon/v1";

static DISABLED: AtomicBool = AtomicBool::new(false);

/// Turn all framework markers off for this process. There is no call that turns them on
/// again.
///
/// Call it before you build models, servers and routers. The [module](self) lists when
/// each marker reads the switch.
pub fn disable() {
    DISABLED.store(true, Ordering::Relaxed);
}

/// Whether the framework markers are on.
pub fn enabled() -> bool {
    !DISABLED.load(Ordering::Relaxed)
}

/// The `User-Agent` token `paigasus-helikon/<version>`, or `None` when the markers are
/// off.
///
/// The model providers set it on the HTTP client that they build. A client that you pass
/// to a provider keeps its own `User-Agent`. To keep the token on such a client, put your
/// token before this one:
///
/// ```
/// use paigasus_helikon_core::markers;
///
/// let user_agent = match markers::user_agent() {
///     Some(helikon) => format!("my-app/1.0 {helikon}"),
///     None => "my-app/1.0".to_owned(),
/// };
/// assert!(user_agent.starts_with("my-app/1.0"));
/// ```
pub fn user_agent() -> Option<String> {
    enabled().then(|| format!("paigasus-helikon/{VERSION}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only the default is tested here: `disable` is process-wide, so the facade tests it
    // in a test binary of its own.
    #[test]
    fn the_token_names_the_framework_and_the_version() {
        assert_eq!(
            user_agent(),
            Some(format!("paigasus-helikon/{}", env!("CARGO_PKG_VERSION")))
        );
    }
}
