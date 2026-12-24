//! `OpenAiModel` — the public [`paigasus_helikon_core::Model`]
//! implementation. Internally dispatches via a [`Backend`] enum to the
//! Chat-Completions or Responses-API code paths.

use async_openai::config::OpenAIConfig;
use async_trait::async_trait;
use futures_core::stream::BoxStream;
use paigasus_helikon_core::{
    CancellationToken, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest,
};

use crate::builder::{OpenAiModelBuilder, OutputLimitField};
use crate::capabilities::Backend;

/// OpenAI provider — supports both Chat Completions and the Responses API.
///
/// Construct via [`Self::chat`] or [`Self::responses`].
#[derive(Debug)]
pub struct OpenAiModel {
    pub(crate) model_id: String,
    pub(crate) backend: Backend,
    pub(crate) http: reqwest::Client,
    pub(crate) config: OpenAIConfig,
    pub(crate) capabilities: ModelCapabilities,
    pub(crate) output_limit_field: OutputLimitField,
    provider_name: String,
}

impl OpenAiModel {
    /// Construct a Chat Completions model builder.
    pub fn chat(model_id: impl Into<String>) -> OpenAiModelBuilder {
        OpenAiModelBuilder::new(model_id, Backend::Chat)
    }

    /// Construct a Responses API model builder.
    pub fn responses(model_id: impl Into<String>) -> OpenAiModelBuilder {
        OpenAiModelBuilder::new(model_id, Backend::Responses)
    }

    pub(crate) fn new(
        model_id: String,
        backend: Backend,
        http: reqwest::Client,
        config: OpenAIConfig,
        capabilities: ModelCapabilities,
        output_limit_field: OutputLimitField,
        provider_name: String,
    ) -> Self {
        Self {
            model_id,
            backend,
            http,
            config,
            capabilities,
            output_limit_field,
            provider_name,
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
