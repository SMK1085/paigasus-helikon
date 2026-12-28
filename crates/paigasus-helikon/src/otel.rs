//! The OpenTelemetry scope of Helikon. Enabled via the `otel` feature.
//!
//! Helikon emits `tracing` spans and exports nothing. The app owns the exporter and the
//! `tracing-opentelemetry` layer. Use [`tracer`] for that layer, so that the scope of
//! the spans names Helikon:
//!
//! ```no_run
//! # fn run<P: opentelemetry::trace::TracerProvider>(provider: P) {
//! let tracer = paigasus_helikon::otel::tracer(&provider);
//! // tracing_opentelemetry::layer().with_tracer(tracer)
//! # }
//! ```
//!
//! The scope name is a framework marker: a hint for tools, not proof. With
//! [`markers::disable`] the scope has no name
//! and no version.
//!
//! [`markers::disable`]: paigasus_helikon_core::markers::disable

use opentelemetry::{trace::TracerProvider, InstrumentationScope};
use paigasus_helikon_core::markers;

/// The scope name `paigasus-helikon` with the version of this crate. With the markers off,
/// the name is empty and there is no version.
pub fn instrumentation_scope() -> InstrumentationScope {
    if markers::enabled() {
        InstrumentationScope::builder("paigasus-helikon")
            .with_version(env!("CARGO_PKG_VERSION"))
            .build()
    } else {
        InstrumentationScope::builder("").build()
    }
}

/// A tracer of `provider` with the scope from [`instrumentation_scope`].
pub fn tracer<P: TracerProvider>(provider: &P) -> P::Tracer {
    provider.tracer_with_scope(instrumentation_scope())
}
