//! `GeminiModel` — public [`paigasus_helikon_core::Model`] implementation.

use std::sync::Arc;

use async_stream::stream;
use async_trait::async_trait;
use eventsource_stream::EventStreamError;
use futures_core::stream::BoxStream;
use futures_util::{StreamExt, TryStreamExt};
use paigasus_helikon_core::{
    CancellationToken, Model, ModelCapabilities, ModelError, ModelEvent, ModelRequest,
};

use crate::auth::Auth;
use crate::builder::{BuildError, Config, GeminiModelBuilder, Transport};
use crate::cut_guard::cut_kind;
use crate::error::{classify_http, classify_in_stream, parse_retry_after_ms, transport_error};
use crate::error_body::read_limited_body;
use crate::sse::GeminiChunk;
use crate::sse_body::sse_events;
use crate::stream::StreamTranslator;
use crate::transport::{auth_header, stream_url};

/// Google Gemini provider (Developer API + Vertex).
#[derive(Debug, Clone)]
pub struct GeminiModel(pub(crate) Arc<Config>);

impl GeminiModel {
    /// Developer-API builder (API key).
    pub fn developer(model_id: impl Into<String>) -> GeminiModelBuilder {
        GeminiModelBuilder::new(model_id, Transport::Developer)
    }
    /// Vertex-AI builder (project + location + bearer/token-provider).
    pub fn vertex(
        model_id: impl Into<String>,
        project: impl Into<String>,
        location: impl Into<String>,
    ) -> GeminiModelBuilder {
        GeminiModelBuilder::new(
            model_id,
            Transport::Vertex {
                project: project.into(),
                location: location.into(),
            },
        )
    }
    /// Developer API from `GEMINI_API_KEY` (fallback `GOOGLE_API_KEY`).
    pub fn from_env(model_id: impl Into<String>) -> Result<Self, BuildError> {
        let key = std::env::var("GEMINI_API_KEY")
            .or_else(|_| std::env::var("GOOGLE_API_KEY"))
            .map_err(|_| BuildError::MissingApiKey)?;
        Self::developer(model_id).api_key(key).build()
    }

    /// Vertex AI from the ambient environment, authenticating via Application
    /// Default Credentials (ADC).
    ///
    /// Reads `GOOGLE_CLOUD_PROJECT` (required) and `GOOGLE_CLOUD_LOCATION`
    /// (defaults to `global`), then discovers ADC credentials through
    /// [`crate::AdcTokenProvider`]. Enabled by the `vertex-adc` cargo feature.
    #[cfg(feature = "vertex-adc")]
    pub async fn vertex_from_env(model_id: impl Into<String>) -> Result<Self, BuildError> {
        let project =
            std::env::var("GOOGLE_CLOUD_PROJECT").map_err(|_| BuildError::MissingVertexProject)?;
        let location =
            std::env::var("GOOGLE_CLOUD_LOCATION").unwrap_or_else(|_| "global".to_owned());
        let provider = crate::auth::AdcTokenProvider::from_env()
            .await
            .map_err(|e| BuildError::Adc(e.to_string()))?;
        Self::vertex(model_id, project, location)
            .token_provider(provider)
            .build()
    }

    pub(crate) fn from_config(cfg: Config) -> Self {
        Self(Arc::new(cfg))
    }
}

#[async_trait]
impl Model for GeminiModel {
    async fn invoke(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<ModelEvent, ModelError>>, ModelError> {
        let cfg = self.0.clone();
        let prepared = crate::translate::build_request(&cfg, &request)?;
        let url = stream_url(&cfg);

        // Resolve the auth header up-front (async for Auth::Token), inside the
        // caller's await so a token-fetch failure returns Err from invoke.
        let (header_name, header_value) = match &cfg.auth {
            Auth::Token(p) => {
                let tok = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(ModelError::Unavailable),
                    t = p.token() => t?,
                };
                (reqwest::header::AUTHORIZATION, format!("Bearer {tok}"))
            }
            other => auth_header(other)?,
        };

        let client = cfg.http.clone();
        let body = prepared.body;

        let s = stream! {
            let send_fut = client
                .post(&url)
                .header(header_name, header_value)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .json(&body)
                .send();

            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                r = send_fut => match r {
                    Ok(r) => r,
                    Err(e) => { yield Err(transport_error(e)); return; }
                },
            };

            let status = response.status();
            if !status.is_success() {
                let retry_after_ms = parse_retry_after_ms(response.headers());
                let body = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    b = read_limited_body(response) => b,
                };
                yield Err(classify_http(
                    status.as_u16(),
                    body.as_deref().map_err(|r| *r),
                    retry_after_ms,
                ));
                return;
            }

            // reqwest sets no URL on a body error today; strip it anyway, in case a later version does.
            let body = response.bytes_stream().map_err(reqwest::Error::without_url);
            let mut event_stream = sse_events(body);
            let mut translator = StreamTranslator::new(cfg.model_id.clone(), cfg.transport.api_name());
            loop {
                let next = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    n = event_stream.next() => n,
                };
                match next {
                    None => {
                        for ev in end_of_stream(&mut translator) {
                            // No item after cancellation, also inside one batch (SMA-899).
                            if cancel.is_cancelled() {
                                return;
                            }
                            yield Ok(ev);
                        }
                        return;
                    }
                    Some(Err(e)) => {
                        // A cut after a complete turn ends the turn as a clean
                        // end does (SMA-898).
                        match &e {
                            EventStreamError::Transport(t) if translator.complete_if_cut() => {
                                tracing::warn!(
                                    target: "paigasus::gemini::sse",
                                    kind = cut_kind(t),
                                    "response body cut after a complete turn"
                                );
                            }
                            _ => {
                                yield Err(ModelError::Transport(e.to_string()));
                                return;
                            }
                        }
                        for ev in end_of_stream(&mut translator) {
                            // No item after cancellation, also inside one batch (SMA-899).
                            if cancel.is_cancelled() {
                                return;
                            }
                            yield Ok(ev);
                        }
                        return;
                    }
                    Some(Ok(event)) => {
                        if event.data == "[DONE]" {
                            for ev in end_of_stream(&mut translator) {
                                // No item after cancellation, also inside one batch (SMA-899).
                                if cancel.is_cancelled() {
                                    return;
                                }
                                yield Ok(ev);
                            }
                            return;
                        }
                        let chunk: GeminiChunk = match serde_json::from_str(&event.data) {
                            Ok(c) => c,
                            Err(parse_err) => {
                                // A bad sibling field must not hide an error.
                                if let Some(error) = serde_json::from_str::<serde_json::Value>(&event.data)
                                    .ok()
                                    .and_then(|v| v.get("error").filter(|e| !e.is_null()).cloned())
                                {
                                    yield Err(classify_in_stream(&error));
                                    return;
                                }
                                tracing::warn!(
                                    target: "paigasus::gemini::sse",
                                    %parse_err, event_len = event.data.len(),
                                    "unparseable SSE event payload"
                                );
                                translator.note_skipped_chunk();
                                continue;
                            }
                        };
                        for ev in translator.consume(chunk) {
                            // No item after cancellation, also inside one batch (SMA-899).
                            if cancel.is_cancelled() {
                                return;
                            }
                            let is_err = ev.is_err();
                            yield ev;
                            if is_err { return; }
                        }
                    }
                }
            }
        };
        Ok(Box::pin(s))
    }

    fn capabilities(&self) -> ModelCapabilities {
        self.0.capabilities
    }
    fn provider(&self) -> &str {
        "gemini"
    }
    fn model(&self) -> &str {
        &self.0.model_id
    }
}

/// Flush the translator at the end of the stream.
///
/// A clean end, `[DONE]`, and a cut after a complete turn reach this point. The
/// loop returns at each other error. If the flush gives no events, the stream
/// had no `finishReason`. The log has no response content.
fn end_of_stream(translator: &mut StreamTranslator) -> Vec<ModelEvent> {
    let events = translator.finish();
    if events.is_empty() {
        tracing::warn!(
            target: "paigasus::gemini::sse",
            "stream ended without a finishReason"
        );
    }
    events
}

impl GeminiModelBuilder {
    /// Validate inputs and materialize the [`GeminiModel`].
    pub fn build(self) -> Result<GeminiModel, BuildError> {
        Ok(GeminiModel::from_config(self.build_config()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paigasus_helikon_core::{ContentPart, Item, Model};

    #[test]
    fn getters() {
        let m = GeminiModel::developer("gemini-3.8-flash")
            .api_key("k")
            .build()
            .unwrap();
        assert_eq!(m.provider(), "gemini");
        assert_eq!(m.model(), "gemini-3.8-flash");
        assert!(m.capabilities().streaming);
    }

    /// reqwest puts the URL in its error text. A URL with no scheme parses (the
    /// user name is read as the scheme), so `build` accepts it.
    #[tokio::test]
    async fn transport_error_from_invoke_has_no_base_url() {
        let m = GeminiModel::developer("gemini-3.8-flash")
            .api_key("k")
            .base_url("user:SECRET@secret-host.example:4000")
            .build()
            .unwrap();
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
