//! Google Gemini provider for the Paigasus Helikon SDK.
//!
//! # Overview
//!
//! This crate implements [`paigasus_helikon_core::Model`] for Google Gemini,
//! covering both the **Developer API** (API key) and **Vertex AI**
//! (OAuth bearer / [`TokenProvider`]).
//!
//! ## Public surface
//!
//! - [`GeminiModel`] — the `Model` implementation. Constructed via the fluent
//!   [`GeminiModelBuilder`] or the convenience shorthands below.
//! - [`GeminiModelBuilder`] — returned by [`GeminiModel::developer`] and
//!   [`GeminiModel::vertex`]. Call `.build()` to materialise the model.
//! - [`TokenProvider`] — trait for per-request Vertex bearer-token refresh.
//!   Implement it to supply rotating tokens (e.g. Workload Identity Federation).
//! - `AdcTokenProvider` (feature `vertex-adc`) — Application Default
//!   Credentials implementation backed by `gcp_auth`. Use
//!   `GeminiModel::vertex_from_env` for the one-call path.
//! - [`BuildError`] — validation errors raised by `.build()`.
//!
//! ## Transports
//!
//! **Developer API** — authenticates with an API key:
//!
//! ```ignore
//! use paigasus_helikon_providers_gemini::GeminiModel;
//! # fn f() -> Result<(), Box<dyn std::error::Error>> {
//! // Reads GEMINI_API_KEY or GOOGLE_API_KEY from the environment.
//! let model = GeminiModel::from_env("gemini-3.8-flash")?;
//! # Ok(()) }
//! ```
//!
//! **Vertex AI** — authenticates with a bearer token or [`TokenProvider`]:
//!
//! ```ignore
//! use paigasus_helikon_providers_gemini::GeminiModel;
//! # async fn f() -> Result<(), Box<dyn std::error::Error>> {
//! // vertex-adc feature: reads GOOGLE_CLOUD_PROJECT + GOOGLE_CLOUD_LOCATION.
//! let model = GeminiModel::vertex_from_env("gemini-3.8-flash").await?;
//! # Ok(()) }
//! ```
//!
//! ## Structured output
//!
//! Set `ModelSettings::response_format` to `ResponseFormat::JsonSchema`. The
//! provider passes the schema directly to Gemini's `generationConfig.responseSchema`
//! field (native structured output — no forced-tool synthesis). A JSON-Schema
//! sanitizer runs automatically to strip unsupported keywords and rewrite
//! incompatible constructs before sending.
//!
//! Note: Gemini rejects requests that combine `responseSchema` with active
//! function calling. The provider returns a conflict error before sending if
//! the request has non-empty tools OR a tool choice other than `None`.
//!
//! ## Limitations
//!
//! Remote-URL images, audio parts, and non-text tool-result parts are silently
//! dropped during request translation. Reasoning streaming (`ModelEvent::ReasoningDelta`)
//! is not yet emitted by this provider.
//!
//! Tool loops work with thought signatures. The provider keeps each signature
//! and sends it back on its own call. When no call in a model content of the
//! current turn has a valid signature, it puts the documented dummy value on
//! each call of that content. The dummy is live-tested only on
//! `gemini-3.8-flash` (Developer API). Vertex signatures are not live-tested.
//! Text-level signatures are not sent back.
//!
//! A request that ends with a model turn gets a `user` text turn "Continue."
//! appended, because Gemini rejects such a request.
//!
//! Gemini 1.x and 2.x models are not supported. A model id that the crate does
//! not know reports a conservative capability set (streaming and tools). Use
//! `.with_capabilities()` on the builder to set other values.

/// Key under which this crate stores its data in `ProviderData` parts and events.
pub const PROVIDER_DATA_KEY: &str = "gemini";

mod auth;
mod builder;
mod capabilities;
mod cut_guard;
mod error;
mod error_body;
mod model;
mod sse;
mod sse_body;
mod stream;
mod translate;
mod transport;

#[cfg(test)]
mod live_round_trip;

#[cfg(feature = "vertex-adc")]
pub use auth::AdcTokenProvider;
pub use auth::TokenProvider;
pub use builder::{BuildError, GeminiModelBuilder};
pub use model::GeminiModel;
