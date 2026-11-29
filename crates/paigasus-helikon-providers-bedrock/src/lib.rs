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
mod builder;
mod capabilities;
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
