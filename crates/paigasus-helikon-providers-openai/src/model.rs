//! `OpenAiModel` — the public [`paigasus_helikon_core::Model`]
//! implementation. Internally dispatches via a [`Backend`] enum to the
//! Chat-Completions or Responses-API code paths.

use std::fmt;

use async_openai::config::{Config, OpenAIConfig, OPENAI_API_BASE};
use async_trait::async_trait;
use futures_core::stream::BoxStream;
use paigasus_helikon_core::{
    CancellationToken, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest,
};

use crate::builder::{OpenAiModelBuilder, OutputLimitField, ReasoningEffort};
use crate::capabilities::Backend;

/// OpenAI provider — supports both Chat Completions and the Responses API.
///
/// Construct via [`Self::chat`] or [`Self::responses`].
pub struct OpenAiModel {
    pub(crate) model_id: String,
    pub(crate) backend: Backend,
    pub(crate) http: reqwest::Client,
    pub(crate) config: OpenAIConfig,
    pub(crate) capabilities: ModelCapabilities,
    pub(crate) output_limit_field: OutputLimitField,
    provider_name: String,
    pub(crate) store: Option<bool>,
    pub(crate) reasoning_effort: Option<ReasoningEffort>,
}

/// Writes a base URL other than the default as `<redacted>`, because it can
/// hold a secret. `OpenAIConfig` hides the key, but it writes the base URL as
/// it is.
impl fmt::Debug for OpenAiModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let base = match self.config.api_base() {
            OPENAI_API_BASE => OPENAI_API_BASE,
            _ => "<redacted>",
        };
        f.debug_struct("OpenAiModel")
            .field("model_id", &self.model_id)
            .field("provider_name", &self.provider_name)
            .field("backend", &self.backend)
            .field("http", &self.http)
            .field("config", &self.config.clone().with_api_base(base))
            .field("capabilities", &self.capabilities)
            .field("output_limit_field", &self.output_limit_field)
            .field("store", &self.store)
            .field("reasoning_effort", &self.reasoning_effort)
            .finish()
    }
}

impl OpenAiModel {
    /// A copy for a stream that builds a request after `invoke` returns.
    pub(crate) fn copy_for_stream(&self) -> Self {
        Self::new(
            self.model_id.clone(),
            self.backend,
            self.http.clone(),
            self.config.clone(),
            self.capabilities,
            self.output_limit_field,
            self.provider_name.clone(),
            self.store,
            self.reasoning_effort,
        )
    }

    /// Construct a Chat Completions model builder.
    pub fn chat(model_id: impl Into<String>) -> OpenAiModelBuilder {
        OpenAiModelBuilder::new(model_id, Backend::Chat)
    }

    /// Construct a Responses API model builder.
    pub fn responses(model_id: impl Into<String>) -> OpenAiModelBuilder {
        OpenAiModelBuilder::new(model_id, Backend::Responses)
    }

    // Each argument is one field, and the builder is the only caller.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        model_id: String,
        backend: Backend,
        http: reqwest::Client,
        config: OpenAIConfig,
        capabilities: ModelCapabilities,
        output_limit_field: OutputLimitField,
        provider_name: String,
        store: Option<bool>,
        reasoning_effort: Option<ReasoningEffort>,
    ) -> Self {
        Self {
            model_id,
            backend,
            http,
            config,
            capabilities,
            output_limit_field,
            provider_name,
            store,
            reasoning_effort,
        }
    }
}

#[async_trait]
impl Model for OpenAiModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        match self.backend {
            Backend::Chat => crate::backend::chat::invoke(self, request, cancel).await,
            Backend::Responses => crate::backend::responses::invoke(self, request, cancel).await,
        }
    }

    fn capabilities(&self) -> ModelCapabilities {
        self.capabilities
    }

    fn provider(&self) -> &str {
        &self.provider_name
    }

    fn model(&self) -> &str {
        &self.model_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_and_model_getters() {
        let m = OpenAiModel::chat("gpt-4o")
            .api_key("sk-test")
            .build()
            .unwrap();
        assert_eq!(m.provider(), "openai");
        assert_eq!(m.model(), "gpt-4o");
    }

    #[test]
    fn provider_name_sets_the_provider_of_both_backends() {
        for builder in [OpenAiModel::chat("m"), OpenAiModel::responses("m")] {
            let m = builder
                .provider_name("openai_compatible")
                .api_key("sk-test")
                .build()
                .unwrap();
            assert_eq!(m.provider(), "openai_compatible");
            assert_eq!(m.model(), "m");
        }
    }
}
