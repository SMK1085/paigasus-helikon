//! OpenAI provider — Chat Completions + Responses APIs for the Paigasus
//! Helikon SDK.
//!
//! See [SMA-316] for the design. The public surface is [`OpenAiModel`] (a
//! [`paigasus_helikon_core::Model`] implementation) and its
//! [`OpenAiModelBuilder`].
//!
//! # Quick start
//!
//! ```ignore
//! // Ignored under doctest because the example reads OPENAI_API_KEY
//! // from env, which isn't available in `cargo doc` runs.
//! use paigasus_helikon_providers_openai::OpenAiModel;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let _model = OpenAiModel::responses("gpt-6-luna").build()?;  // reads OPENAI_API_KEY
//! # Ok(()) }
//! ```
//!
//! # Stored responses and reasoning (Responses API)
//!
//! The Responses API stores each response by default.
//! [`OpenAiModelBuilder::store`] with `false` turns this off. The provider
//! then asks for the encrypted reasoning.
//! [`paigasus_helikon_core::ModelSettings::previous_response_id`] needs a
//! stored response.
//!
//! A response with reasoning items, or with a message `phase`, gives one
//! [`paigasus_helikon_core::ContentPart::ProviderData`] part with the key
//! [`PROVIDER_DATA_KEY`]. Keep these parts in the stored history, and do not
//! change them. The shape of their data is private. The next request sends a
//! reasoning item back only to a model with the same provider name and the
//! same model name. The output item that followed it must also be in the
//! request. With `store(false)`, the item must also have encrypted content.
//! A request with `previous_response_id` ignores these parts.
//!
//! The provider sends a request one more time, with no reasoning items, after
//! an HTTP 400 with the code `invalid_encrypted_content`, if the request had a
//! reasoning item. It does the same after an HTTP 404, if the request had a
//! reasoning item without encrypted content. A 404 for a different reason
//! also gives this second request. The provider writes one WARN line. If the
//! second request also fails, you get its error. Each later request of that
//! history with the same model and settings is then also sent two times. To
//! stop this, remove the parts with `provider == PROVIDER_DATA_KEY` from the
//! stored history.
//!
//! OpenAI can also remove reasoning items and give no error. From GPT-6.2 on,
//! this can occur if the history before a reasoning item changed. When OpenAI
//! reports removed input items, the provider writes one INFO line with
//! `removed_items`.
//!
//! [SMA-316]: https://linear.app/smaschek/issue/SMA-316

mod backend;
mod builder;
mod capabilities;
mod error;
mod model;
#[cfg(test)]
mod test_tracing;
mod translate;

pub use builder::{BuildError, OpenAiModelBuilder, OutputLimitField};
pub use model::OpenAiModel;
pub use translate::layout::PROVIDER_DATA_KEY;
