//! `AnthropicModel` — public [`Model`] implementation.

use std::sync::Arc;

use async_stream::stream;
use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt};
use paigasus_helikon_core::{
    CancellationToken, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest,
};

use crate::builder::{AnthropicModelBuilder, Config};
use crate::error::{failure_from_body, parse_retry_after_ms, transport_error, SendFailure};
use crate::error_body::read_limited_body;
use crate::fallback::send_with_fallback;
use crate::http::{build_headers, messages_url};
use crate::policy::{ForcedChoicePolicy, OutputPath};
use crate::settings::ExtendedThinking;
use crate::sse::AnthropicEvent;
use crate::sse_body::sse_events;
use crate::stream::MessageTranslator;
use crate::translate::build_body;

/// Anthropic provider — Messages API.
///
/// Construct via [`Self::messages`].
#[derive(Debug)]
pub struct AnthropicModel {
    pub(crate) cfg: Config,
    /// The output path for this handle. It is shared by all calls on the handle.
    pub(crate) policy: Arc<ForcedChoicePolicy>,
}

impl AnthropicModel {
    /// Construct a Messages-API model builder.
    pub fn messages(model_id: impl Into<String>) -> AnthropicModelBuilder {
        AnthropicModelBuilder::new(model_id)
    }

    pub(crate) fn from_config(cfg: Config) -> Self {
        let manual_thinking = matches!(cfg.extended_thinking, ExtendedThinking::Enabled { .. });
        let policy = Arc::new(ForcedChoicePolicy::new(&cfg.model_id, manual_thinking));
        Self { cfg, policy }
    }

    /// Build a handle with no static rule, so that only a runtime rejection selects the native path.
    #[cfg(test)]
    pub(crate) fn from_config_without_static_rule(cfg: Config) -> Self {
        let manual_thinking = matches!(cfg.extended_thinking, ExtendedThinking::Enabled { .. });
        let policy = Arc::new(ForcedChoicePolicy::without_static_rule(manual_thinking));
        Self { cfg, policy }
    }
}

/// Post one body. A non-success status reads the error body once, with a time limit and a size
/// limit, and gives a `SendFailure`.
async fn post_once(
    client: reqwest::Client,
    url: String,
    headers: reqwest::header::HeaderMap,
    body: serde_json::Value,
) -> Result<reqwest::Response, SendFailure> {
    let response = client
        .post(&url)
        .headers(headers)
        .json(&body)
        .send()
        .await
        .map_err(|e| SendFailure {
            error: transport_error(e),
            forced_choice_rejected: false,
        })?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let retry_after_ms = parse_retry_after_ms(response.headers());
    let body = read_limited_body(response).await;
    Err(failure_from_body(
        status.as_u16(),
        body.as_deref().map_err(|r| *r),
        retry_after_ms,
    ))
}

#[async_trait]
impl Model for AnthropicModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        let first = build_body(&self.cfg, &request, self.policy.path())?;
        // The native body is built only when the forced request is rejected (R2.6), so the
        // forced path never runs the native schema transform. A forced request moves the
        // request and a copy of the config into the closure; otherwise both drop here.
        let native = first.has_forced_tool_choice().then(|| {
            let cfg = self.cfg.clone();
            move || build_body(&cfg, &request, OutputPath::Native)
        });
        let headers = build_headers(&self.cfg);
        let url = messages_url(&self.cfg);
        let client = self.cfg.http.clone();
        let policy = Arc::clone(&self.policy);
        let model_id = self.cfg.model_id.clone();

        let s = stream! {
            let send = |body: serde_json::Value| {
                let client = client.clone();
                let url = url.clone();
                let headers = headers.clone();
                async move { post_once(client, url, headers, body).await }
            };
            // One `select!` wraps the whole send, the fallback and the error-body reads.
            let sent = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                r = send_with_fallback(&policy, &model_id, first, native, send) => match r {
                    Ok(sent) => sent,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                },
            };
            let response = sent.output;

            // reqwest sets no URL on a body error today; strip it anyway, in case a later version does.
            let body = response.bytes_stream().map_err(reqwest::Error::without_url);
            let mut event_stream = sse_events(body);
            let mut translator = MessageTranslator::new(sent.synthesizing_output);

            loop {
                let next = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    n = event_stream.next() => n,
                };
                match next {
                    // Stream exhausted normally (clean EOF). Flush a stop
                    // reason buffered by `message_delta` when `message_stop`
                    // never arrived, so the consumer always sees a terminal
                    // event. Deliberately NOT done on the cancellation arm
                    // above or the transport-error arm (below). The
                    // transport-error arm and the translator-error arm send
                    // their error through `gate_stream_error`, which drops
                    // an error after the terminal event.
                    None => {
                        for terminal in translator.finish() {
                            // No event after cancellation, so no Finish after cancel.
                            if cancel.is_cancelled() { return; }
                            yield terminal;
                        }
                        return;
                    }
                    Some(Err(e)) => {
                        if let Some(e) = translator
                            .gate_stream_error(ModelError::Transport(e.to_string()))
                        {
                            yield Err(e);
                        }
                        return;
                    }
                    Some(Ok(event)) => {
                        let parsed: AnthropicEvent = match serde_json::from_str(&event.data) {
                            Ok(p) => p,
                            Err(parse_err) => {
                                // Log structured metadata only — the raw payload
                                // may contain user/model/tool content and must
                                // not be written to logs.
                                tracing::warn!(
                                    target: "paigasus::anthropic::sse",
                                    %parse_err,
                                    event_len = event.data.len(),
                                    event_name = %event.event,
                                    "unparseable SSE event payload",
                                );
                                continue;
                            }
                        };
                        match translator.consume(parsed) {
                            Err(e) => {
                                if let Some(e) = translator.gate_stream_error(e) {
                                    yield Err(e);
                                }
                                return;
                            }
                            Ok(events) => {
                                for ev in events {
                                    // No event after cancellation, so no Finish after cancel.
                                    if cancel.is_cancelled() { return; }
                                    yield ev;
                                }
                            }
                        }
                    }
                }
            }
        };

        Ok(Box::pin(s))
    }

    fn capabilities(&self) -> ModelCapabilities {
        self.cfg.capabilities
    }

    fn provider(&self) -> &str {
        crate::PROVIDER_ID
    }

    fn model(&self) -> &str {
        &self.cfg.model_id
    }
}

impl AnthropicModelBuilder {
    /// Resolve auth, validate inputs, materialize the [`AnthropicModel`].
    pub fn build(self) -> Result<AnthropicModel, crate::BuildError> {
        Ok(AnthropicModel::from_config(self.build_config()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paigasus_helikon_core::{ContentPart, Item};

    #[test]
    fn capabilities_reflects_builder_lookup() {
        crate::test_support::install_crypto_provider();
        let m = AnthropicModel::messages("claude-sonnet-4-6")
            .api_key("sk-test")
            .build()
            .unwrap();
        let c = m.capabilities();
        assert!(c.streaming);
        assert!(c.tools);
        assert!(c.prompt_caching);
    }

    #[test]
    fn provider_and_model_getters() {
        crate::test_support::install_crypto_provider();
        let m = AnthropicModel::messages("claude-sonnet-4-6")
            .api_key("sk-test")
            .build()
            .unwrap();
        assert_eq!(m.provider(), crate::PROVIDER_ID);
        assert_eq!(m.provider(), "anthropic");
        assert_eq!(m.model(), "claude-sonnet-4-6");
    }

    #[test]
    fn static_rule_selects_the_native_path_and_the_test_constructor_skips_it() {
        crate::test_support::install_crypto_provider();
        let cfg = || {
            AnthropicModel::messages("claude-sonnet-5-5")
                .api_key("sk-test")
                .build_config()
                .unwrap()
        };
        assert_eq!(
            AnthropicModel::from_config(cfg()).policy.path(),
            OutputPath::Native
        );
        assert_eq!(
            AnthropicModel::from_config_without_static_rule(cfg())
                .policy
                .path(),
            OutputPath::ForcedTool
        );
    }

    #[test]
    fn manual_thinking_selects_the_native_path_and_adaptive_does_not() {
        crate::test_support::install_crypto_provider();
        let path = |id: &str, t: ExtendedThinking| {
            let cfg = AnthropicModel::messages(id)
                .api_key("sk-test")
                .extended_thinking(t)
                .build_config()
                .unwrap();
            AnthropicModel::from_config(cfg).policy.path()
        };
        assert_eq!(
            path(
                "claude-haiku-4-5",
                ExtendedThinking::Enabled {
                    budget_tokens: 1024
                }
            ),
            OutputPath::Native
        );
        assert_eq!(
            path("claude-haiku-5-5", ExtendedThinking::Adaptive),
            OutputPath::ForcedTool
        );
        assert_eq!(
            path("claude-sonnet-5", ExtendedThinking::Disabled),
            OutputPath::ForcedTool
        );
    }

    /// reqwest puts the URL in its error text. A URL with no scheme parses (the
    /// user name is read as the scheme), so `build` accepts it.
    #[tokio::test]
    async fn transport_error_from_invoke_has_no_base_url() {
        crate::test_support::install_crypto_provider();
        let m = AnthropicModel::messages("claude-sonnet-4-6")
            .api_key("sk-test")
            .base_url("user:SECRET@secret-host.example:4000/v1")
            .build()
            .unwrap();
        // An empty request fails before the send, so the request has one message.
        let mut request = ModelRequest::default();
        request.messages = vec![Item::UserMessage {
            content: vec![ContentPart::Text { text: "hi".into() }],
        }];
        let result = m.invoke(request, CancellationToken::new()).await;
        let err = match result {
            Ok(mut stream) => stream
                .next()
                .await
                .expect("one item")
                .expect_err("the URL has no http scheme"),
            Err(e) => e,
        };
        assert!(matches!(err, ModelError::Transport(_)), "{err:?}");
        let out = format!("{err} {err:?}");
        assert!(!out.to_lowercase().contains("secret"), "{out}");
        assert!(
            out.contains("check that it starts with http:// or https://"),
            "{out}"
        );
    }
}
