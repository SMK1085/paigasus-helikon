//! `GeminiModelBuilder` — fluent constructor for [`crate::GeminiModel`].

use std::sync::Arc;

use paigasus_helikon_core::ModelCapabilities;

use crate::auth::{Auth, TokenProvider};

/// Transport selected at construction.
#[derive(Debug, Clone)]
pub(crate) enum Transport {
    Developer,
    Vertex { project: String, location: String },
}

impl Transport {
    /// Short name of the API, stored beside a thought signature.
    pub(crate) fn api_name(&self) -> &'static str {
        match self {
            Transport::Developer => "developer",
            Transport::Vertex { .. } => "vertex",
        }
    }
}

/// Errors raised while building a [`crate::GeminiModel`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    /// `GEMINI_API_KEY`/`GOOGLE_API_KEY` not set and no `api_key` supplied.
    #[error("GEMINI_API_KEY/GOOGLE_API_KEY not set and no api_key supplied")]
    MissingApiKey,
    /// The supplied API key is blank (whitespace-only).
    #[error("api key is empty")]
    EmptyApiKey,
    /// Vertex transport requires a bearer token or `TokenProvider`.
    #[error("vertex transport requires a bearer token or TokenProvider")]
    MissingVertexAuth,
    /// Vertex transport requires a non-empty project identifier.
    #[error("vertex transport requires a non-empty project")]
    MissingVertexProject,
    /// Vertex transport requires a non-empty location/region.
    #[error("vertex transport requires a non-empty location")]
    MissingVertexLocation,
    /// The auth credential supplied does not match the selected transport.
    #[error("auth credential does not match the selected transport")]
    AuthTransportMismatch,
    /// The supplied `base_url` is not a valid URL. The text is the parse
    /// failure and holds no part of the URL.
    #[error("base_url is not a valid URL: {0}")]
    InvalidBaseUrl(String),
    /// The model id is empty.
    #[error("model id is empty")]
    EmptyModelId,
    /// Application Default Credentials discovery failed (feature `vertex-adc`).
    #[cfg(feature = "vertex-adc")]
    #[error("adc: {0}")]
    Adc(String),
}

/// Builder-baked, immutable per-request config.
#[derive(Clone)]
pub(crate) struct Config {
    pub(crate) http: reqwest::Client,
    pub(crate) base_url: Option<String>,
    pub(crate) model_id: String,
    pub(crate) transport: Transport,
    pub(crate) auth: Auth,
    pub(crate) capabilities: ModelCapabilities,
}

// Hand-written so that no base URL of the caller reaches a `Debug` text. A base
// URL can hold a secret in its userinfo, path or query.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // No `..`, so that a new field does not compile until it is listed here.
        let Self {
            http,
            base_url,
            model_id,
            transport,
            auth,
            capabilities,
        } = self;
        f.debug_struct("Config")
            .field("http", http)
            .field("base_url", &base_url.as_ref().map(|_| "<redacted>"))
            .field("model_id", model_id)
            .field("transport", transport)
            .field("auth", auth)
            .field("capabilities", capabilities)
            .finish()
    }
}

/// Fluent builder for [`crate::GeminiModel`].
pub struct GeminiModelBuilder {
    model_id: String,
    transport: Transport,
    api_key: Option<String>,
    bearer: Option<String>,
    token: Option<Arc<dyn TokenProvider>>,
    base_url: Option<String>,
    http: Option<reqwest::Client>,
    caps_override: Option<ModelCapabilities>,
}

// Hand-written so credential material (`api_key`, `bearer`, `token`) and the
// caller's base URL are never rendered. The derived `Debug` would print the
// secrets verbatim; here we show only their presence. Non-secret fields print
// normally.
impl std::fmt::Debug for GeminiModelBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let present = |o: bool| if o { "<set>" } else { "<unset>" };
        f.debug_struct("GeminiModelBuilder")
            .field("model_id", &self.model_id)
            .field("transport", &self.transport)
            .field("api_key", &present(self.api_key.is_some()))
            .field("bearer", &present(self.bearer.is_some()))
            .field(
                "token",
                &if self.token.is_some() {
                    "<provider>"
                } else {
                    "<none>"
                },
            )
            .field("base_url", &self.base_url.as_ref().map(|_| "<redacted>"))
            .field(
                "http",
                &if self.http.is_some() {
                    "<custom>"
                } else {
                    "<default>"
                },
            )
            .field("caps_override", &present(self.caps_override.is_some()))
            .finish()
    }
}

impl GeminiModelBuilder {
    pub(crate) fn new(model_id: impl Into<String>, transport: Transport) -> Self {
        Self {
            model_id: model_id.into(),
            transport,
            api_key: None,
            bearer: None,
            token: None,
            base_url: None,
            http: None,
            caps_override: None,
        }
    }

    /// Set the Developer-API key.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }
    /// Set a static Vertex bearer token.
    ///
    /// Mutually exclusive with [`token_provider`](Self::token_provider) —
    /// last call wins, so a prior `token_provider` is cleared.
    pub fn bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer = Some(token.into());
        self.token = None;
        self
    }
    /// Set a Vertex token provider (fresh token per request).
    ///
    /// Mutually exclusive with [`bearer_token`](Self::bearer_token) — last
    /// call wins, so a prior `bearer_token` is cleared.
    pub fn token_provider(mut self, p: impl TokenProvider + 'static) -> Self {
        self.token = Some(Arc::new(p));
        self.bearer = None;
        self
    }
    /// Override the API base URL (enables proxies / regional hosts).
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }
    /// Use a caller-provided `reqwest::Client`.
    pub fn http_client(mut self, c: reqwest::Client) -> Self {
        self.http = Some(c);
        self
    }
    /// Override the capability flags.
    pub fn with_capabilities(mut self, c: ModelCapabilities) -> Self {
        self.caps_override = Some(c);
        self
    }

    pub(crate) fn build_config(self) -> Result<Config, BuildError> {
        if self.model_id.trim().is_empty() {
            return Err(BuildError::EmptyModelId);
        }
        if let Some(u) = &self.base_url {
            reqwest::Url::parse(u).map_err(|e| BuildError::InvalidBaseUrl(e.to_string()))?;
        }
        let auth = match &self.transport {
            Transport::Developer => {
                if self.bearer.is_some() || self.token.is_some() {
                    return Err(BuildError::AuthTransportMismatch);
                }
                let key = self.api_key.ok_or(BuildError::MissingApiKey)?;
                if key.trim().is_empty() {
                    return Err(BuildError::EmptyApiKey);
                }
                Auth::ApiKey(key)
            }
            Transport::Vertex { project, location } => {
                if self.api_key.is_some() {
                    return Err(BuildError::AuthTransportMismatch);
                }
                if project.trim().is_empty() {
                    return Err(BuildError::MissingVertexProject);
                }
                if location.trim().is_empty() {
                    return Err(BuildError::MissingVertexLocation);
                }
                if let Some(t) = self.token {
                    Auth::Token(t)
                } else if let Some(b) = self.bearer {
                    if b.trim().is_empty() {
                        return Err(BuildError::MissingVertexAuth);
                    }
                    Auth::Bearer(b)
                } else {
                    return Err(BuildError::MissingVertexAuth);
                }
            }
        };
        let capabilities = self
            .caps_override
            .unwrap_or_else(|| crate::capabilities::lookup(&self.model_id).caps);
        Ok(Config {
            http: self.http.unwrap_or_else(default_http_client),
            base_url: self.base_url,
            model_id: self.model_id,
            transport: self.transport,
            auth,
            capabilities,
        })
    }
}

/// The HTTP client that `build` makes when the caller passes none. It sends the framework
/// marker as its `User-Agent` (see [`paigasus_helikon_core::markers`]).
fn default_http_client() -> reqwest::Client {
    let mut client = reqwest::Client::builder();
    if let Some(user_agent) = paigasus_helikon_core::markers::user_agent() {
        client = client.user_agent(user_agent);
    }
    // `Client::new` panics on the same failure.
    client.build().expect("the default reqwest client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_api_names() {
        assert_eq!(Transport::Developer.api_name(), "developer");
        let v = Transport::Vertex {
            project: "p".to_owned(),
            location: "l".to_owned(),
        };
        assert_eq!(v.api_name(), "vertex");
    }

    use crate::auth::TokenProvider;
    use crate::GeminiModel;
    use async_trait::async_trait;
    use paigasus_helikon_core::{Model, ModelError};

    #[derive(Debug)]
    struct DummyProvider;

    #[async_trait]
    impl TokenProvider for DummyProvider {
        async fn token(&self) -> Result<String, ModelError> {
            Ok("dummy-token".to_owned())
        }
    }

    #[test]
    fn vertex_auth_setters_are_last_call_wins() {
        // token_provider then bearer_token -> Bearer (bearer cleared the provider).
        let cfg = GeminiModel::vertex("gemini-3.8-flash", "proj", "us-central1")
            .token_provider(DummyProvider)
            .bearer_token("ya29")
            .build_config()
            .unwrap();
        assert!(
            matches!(cfg.auth, crate::auth::Auth::Bearer(_)),
            "last-set bearer must win over a prior token_provider"
        );

        // bearer_token then token_provider -> Token (provider cleared the bearer).
        let cfg = GeminiModel::vertex("gemini-3.8-flash", "proj", "us-central1")
            .bearer_token("ya29")
            .token_provider(DummyProvider)
            .build_config()
            .unwrap();
        assert!(
            matches!(cfg.auth, crate::auth::Auth::Token(_)),
            "last-set token_provider must win over a prior bearer"
        );
    }

    #[test]
    fn developer_requires_api_key() {
        let err = GeminiModel::developer("gemini-3.8-flash")
            .build()
            .unwrap_err();
        assert!(matches!(err, crate::BuildError::MissingApiKey));
    }

    #[test]
    fn developer_rejects_empty_api_key() {
        let err = GeminiModel::developer("gemini-3.8-flash")
            .api_key("   ")
            .build()
            .unwrap_err();
        assert!(matches!(err, crate::BuildError::EmptyApiKey));
    }

    #[test]
    fn developer_with_key_builds() {
        let m = GeminiModel::developer("gemini-3.8-flash")
            .api_key("k")
            .build()
            .unwrap();
        assert_eq!(m.model(), "gemini-3.8-flash");
        assert_eq!(m.provider(), "gemini");
    }

    #[test]
    fn vertex_requires_auth() {
        let err = GeminiModel::vertex("gemini-3.8-flash", "proj", "us-central1")
            .build()
            .unwrap_err();
        assert!(matches!(err, crate::BuildError::MissingVertexAuth));
    }

    #[test]
    fn vertex_with_bearer_builds() {
        let m = GeminiModel::vertex("gemini-3.8-flash", "proj", "us-central1")
            .bearer_token("ya29.token")
            .build()
            .unwrap();
        assert_eq!(m.model(), "gemini-3.8-flash");
    }

    #[test]
    fn api_key_in_vertex_mode_is_mismatch() {
        let err = GeminiModel::vertex("gemini-3.8-flash", "p", "l")
            .api_key("k")
            .build()
            .unwrap_err();
        assert!(matches!(err, crate::BuildError::AuthTransportMismatch));
    }

    #[test]
    fn debug_masks_credentials() {
        let dev = GeminiModel::developer("gemini-3.8-flash").api_key("super-secret-key");
        let s = format!("{dev:?}");
        assert!(
            !s.contains("super-secret-key"),
            "api_key leaked into Debug: {s}"
        );
        assert!(s.contains("GeminiModelBuilder"));
        assert!(s.contains("gemini-3.8-flash"));

        let vtx = GeminiModel::vertex("gemini-3.8-flash", "proj", "us-central1")
            .bearer_token("ya29.secret");
        let s = format!("{vtx:?}");
        assert!(!s.contains("ya29.secret"), "bearer leaked into Debug: {s}");
        assert!(s.contains("GeminiModelBuilder"));
        assert!(s.contains("gemini-3.8-flash"));
    }

    const VALID: &str =
        "http://SECRET-user:SECRET-pw@secret-host.example:4000/SECRET-path?key=SECRET-q";
    const BAD: &str =
        "http://SECRET-user:SECRET-pw@secret-host.example:notaport/SECRET-path?key=SECRET-q";

    fn with_base_url(url: &str) -> GeminiModelBuilder {
        GeminiModel::developer("gemini-3.8-flash")
            .api_key("k")
            .base_url(url)
    }

    fn assert_no_url_part(text: &str) {
        assert!(!text.to_lowercase().contains("secret"), "{text}");
    }

    #[test]
    fn invalid_base_url_error_has_no_part_of_the_url() {
        let err = with_base_url(BAD).build_config().unwrap_err();
        assert!(matches!(err, BuildError::InvalidBaseUrl(_)), "{err:?}");
        assert_no_url_part(&format!("{err} {err:?}"));
        assert!(
            err.to_string().starts_with("base_url is not a valid URL: "),
            "{err}"
        );
    }

    #[test]
    fn debug_of_builder_redacts_the_base_url() {
        let text = format!("{:?}", with_base_url(VALID));
        assert_no_url_part(&text);
        assert!(text.contains(r#"base_url: Some("<redacted>")"#), "{text}");
    }

    #[test]
    fn debug_of_model_redacts_the_base_url() {
        let model = with_base_url(VALID).build().unwrap();
        let text = format!("{model:?}");
        assert_no_url_part(&text);
        assert!(text.contains(r#"base_url: Some("<redacted>")"#), "{text}");
    }

    #[test]
    fn debug_of_model_without_base_url_shows_none() {
        let model = GeminiModel::developer("gemini-3.8-flash")
            .api_key("k")
            .build()
            .unwrap();
        let text = format!("{model:?}");
        assert!(text.contains("base_url: None"), "{text}");
    }
}
