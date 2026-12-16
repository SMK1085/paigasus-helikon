//! Amazon Bedrock (Converse API) provider for the Paigasus Helikon SDK.
//!
//! The public surface is [`BedrockModel`] (a [`paigasus_helikon_core::Model`])
//! and its [`BedrockModelBuilder`]. This is the Bedrock **Converse model
//! provider** — distinct from the `runtime-agentcore` crate (the Bedrock
//! *AgentCore runtime*).
//!
//! ```ignore
//! use paigasus_helikon_providers_bedrock::BedrockModel;
//! # async fn f() -> Result<(), Box<dyn std::error::Error>> {
//! let _model = BedrockModel::from_env("global.anthropic.claude-sonnet-5-5").await?;
//! # Ok(()) }
//! ```
//!
//! # Reasoning
//!
//! AWS documents that, when the request has no `thinking` field, Claude 5
//! models (for example Sonnet 5.5) can think adaptively at their default
//! effort. In the probe of 2026-11-29, Sonnet 5.5 with no `thinking` field
//! did not think on a short task (3 of 3 tries). With the default
//! [`ExtendedThinking::Disabled`], the provider sends no `thinking` field and
//! does not send reasoning blocks back. To keep reasoning between tool calls,
//! call [`BedrockModelBuilder::extended_thinking`] with
//! [`ExtendedThinking::Adaptive`] (with an effort) or
//! [`ExtendedThinking::Enabled`]. Call
//! [`BedrockModelBuilder::effort`] to set an [`Effort`]. Call
//! [`BedrockModelBuilder::anthropic_beta`] to add a beta flag. The provider
//! sends these values in `additionalModelRequestFields`. For a model that is
//! not in the Claude family, `build()` returns [`BuildError::NotAnthropicFamily`].
//!
//! The probe of 2026-11-29 found these combinations. Claude Sonnet 5.5 accepts
//! `Adaptive` and an effort, and `Enabled` gives HTTP 400. Claude Sonnet 4.6
//! and Claude Opus 4.6 accept `Adaptive`. Claude Haiku 4.5 accepts `Enabled`
//! and no effort. For another combination, the API error comes back unchanged.
//!
//! The stream keeps each reasoning block and each redacted block as a
//! `ContentPart::ProviderData` part with the key [`PROVIDER_DATA_KEY`]. The next
//! request sends the blocks back unchanged, with `Enabled` or `Adaptive`. The
//! gain was seen only on Haiku 4.5 with `Enabled` and the beta
//! `interleaved-thinking-2025-05-14`. On Sonnet 5.5, `Adaptive` with
//! `Effort::Max` gives reasoning in the first turn only.
//!
//! With thinking on, Claude rejects a forced tool choice. The handle uses the
//! native path from the first request. The crate omits `ToolChoice::Required`
//! and `ToolChoice::Tool` with a notice, and `ResponseFormat::JsonObject`
//! degrades to text. With `Enabled`, `max_output_tokens_default` must be
//! greater than `budget_tokens`. If not, `build()` returns
//! [`BuildError::ThinkingBudgetNotBelowMaxTokens`].
//!
//! The blocks add input tokens: about 50 for each round on Sonnet 5.5, and 110
//! to 160 on Haiku 4.5. If Bedrock rejects a block, each later request fails.
//! To recover, remove every part with `provider == PROVIDER_DATA_KEY`. The
//! reasoning text is stored two times. Data under `"anthropic"` is not sent to
//! Bedrock.
//!
//! # Errors
//!
//! Native structured output accepts only closed object schemas. On the native
//! path, the provider rewrites a `JsonSchema` schema into a closed schema. The
//! closed schema has four documented differences from the input schema (see
//! the crate README). For example, it does not enforce the length of `[T; N]`.
//! Validate the result against the original schema or Rust type when you need
//! a constraint that the closed schema removes. A schema that has no closed
//! form, for example a map (`HashMap<String, V>`) or a recursive type, gives
//! `ModelError::Other` before
//! any request is sent. Its message starts with `the output schema has no form
//! that native structured output accepts:`, followed by the keyword, the
//! pointer into the schema and a remedy. The provider does not fall back to the
//! forced tool for this error. On a handle that sends a forced tool choice
//! first, the forced request goes out as before. If Bedrock rejects its forced
//! choice, the stream yields the schema error and the provider sends no second
//! request.
mod builder;
mod capabilities;
#[cfg(test)]
mod credential_refresh;
mod credential_source;
mod document;
mod error;
mod fallback;
mod family;
#[cfg(test)]
mod live_round_trip;
mod model;
mod policy;
mod provider_data;
mod settings;
mod stream;
#[cfg(test)]
mod test_tracing;
mod translate;

pub use builder::{BedrockModelBuilder, BuildError};
pub use family::ModelFamily;
pub use model::BedrockModel;
pub use settings::{Effort, ExtendedThinking};
pub use translate::schema::{rewrite_tool_schema, Ruleset};

/// The `provider` key of the `ProviderData` parts and events of this crate.
///
/// A host may filter or remove parts by this key. The shape of the `data` of
/// such a part is private and can change.
pub const PROVIDER_DATA_KEY: &str = "bedrock";
