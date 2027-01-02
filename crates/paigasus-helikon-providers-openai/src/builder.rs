//! `OpenAiModelBuilder` — fluent constructor for [`OpenAiModel`].
//!
//! Consumed by [`OpenAiModel::chat`] / [`OpenAiModel::responses`] and
//! produces an [`OpenAiModel`] via [`OpenAiModelBuilder::build`]. Auth
//! defaults to reading `OPENAI_API_KEY` from the environment; explicit
//! [`Self::api_key`] or [`Self::bearer`] override.

use crate::capabilities::{self, Backend};
use crate::model::OpenAiModel;
use async_openai::config::OpenAIConfig;
use paigasus_helikon_core::ModelCapabilities;
use std::fmt;

#[derive(Clone)]
enum AuthSource {
    Env,
    ApiKey(String),
    Bearer(String),
}

/// Never writes the key or the token. [`OpenAiModelBuilder`] derives `Debug`
/// and depends on this.
impl fmt::Debug for AuthSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Env => "Env",
            Self::ApiKey(_) => "ApiKey(<redacted>)",
            Self::Bearer(_) => "Bearer(<redacted>)",
        })
    }
}

/// A base URL of the caller. `Debug` does not show it.
#[derive(Clone)]
struct BaseUrl(String);

impl fmt::Debug for BaseUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt("<redacted>", f)
    }
}

/// The request field that carries the output token limit on Chat Completions.
///
/// The limit is [`paigasus_helikon_core::ModelSettings::max_output_tokens`].
/// Set this with [`OpenAiModelBuilder::output_limit_field`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum OutputLimitField {
    /// `max_tokens`. OpenAI reasoning models refuse it on Chat Completions.
    #[default]
    MaxTokens,
    /// `max_completion_tokens`, which OpenAI reasoning models need.
    MaxCompletionTokens,
}

/// How much the model reasons before it answers.
///
/// Set this with [`OpenAiModelBuilder::reasoning_effort`]. Each model
/// supports only some of these levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReasoningEffort {
    /// `none`.
    None,
    /// `minimal`.
    Minimal,
    /// `low`.
    Low,
    /// `medium`.
    Medium,
    /// `high`.
    High,
    /// `xhigh`.
    XHigh,
    /// `max`.
    Max,
}

impl ReasoningEffort {
    /// The vendor value. The chat and the responses types are the same type.
    pub(crate) fn to_wire(self) -> async_openai::types::chat::ReasoningEffort {
        use async_openai::types::chat::ReasoningEffort as Wire;
        match self {
            Self::None => Wire::None,
            Self::Minimal => Wire::Minimal,
            Self::Low => Wire::Low,
            Self::Medium => Wire::Medium,
            Self::High => Wire::High,
            Self::XHigh => Wire::Xhigh,
            Self::Max => Wire::Max,
        }
    }
}

/// Fluent builder for [`OpenAiModel`].
#[derive(Debug, Clone)]
pub struct OpenAiModelBuilder {
    pub(crate) model_id: String,
    pub(crate) backend: Backend,
    auth: AuthSource,
    base_url: Option<BaseUrl>,
    organization: Option<String>,
    project: Option<String>,
    http_client: Option<reqwest::Client>,
    capabilities_override: Option<ModelCapabilities>,
    output_limit_field: OutputLimitField,
    provider_name: String,
    store: Option<bool>,
    reasoning_effort: Option<ReasoningEffort>,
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

/// Construction-time errors. Runtime errors flow through
/// [`paigasus_helikon_core::ModelError`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    /// `OPENAI_API_KEY` was unset and no explicit auth was supplied.
    #[error("OPENAI_API_KEY not set in environment")]
    MissingApiKey,
    /// `base_url` failed to parse as a URL. The text is the parse failure and
    /// holds no part of the URL.
    #[error("invalid base URL: {0}")]
    InvalidBaseUrl(String),
}

impl OpenAiModelBuilder {
    pub(crate) fn new(model_id: impl Into<String>, backend: Backend) -> Self {
        Self {
            model_id: model_id.into(),
            backend,
            auth: AuthSource::Env,
            base_url: None,
            organization: None,
            project: None,
            http_client: None,
            capabilities_override: None,
            output_limit_field: OutputLimitField::default(),
            provider_name: "openai".to_owned(),
            store: None,
            reasoning_effort: None,
        }
    }

    /// Use the given API key. Last-set auth wins.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.auth = AuthSource::ApiKey(key.into());
        self
    }

    /// Use a pre-minted bearer token (Azure AD, custom proxy). Last-set auth wins.
    pub fn bearer(mut self, token: impl Into<String>) -> Self {
        self.auth = AuthSource::Bearer(token.into());
        self
    }

    /// Override the base URL (LiteLLM, vLLM, Azure-via-proxy, etc.).
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(BaseUrl(url.into()));
        self
    }

    /// Set the name that [`Model::provider`] returns. The default is
    /// `"openai"`. Set it for an OpenAI-compatible server, so that traces do
    /// not name OpenAI in `gen_ai.provider.name`.
    ///
    /// The name is also a part of the origin of stored reasoning and `phase`
    /// (Responses API). It decides if they go back to the model. Keep it the
    /// same for a stored history.
    ///
    /// [`Model::provider`]: paigasus_helikon_core::Model::provider
    pub fn provider_name(mut self, name: impl Into<String>) -> Self {
        self.provider_name = name.into();
        self
    }

    /// Set the `OpenAI-Organization` header.
    pub fn organization(mut self, org: impl Into<String>) -> Self {
        self.organization = Some(org.into());
        self
    }

    /// Set the `OpenAI-Project` header.
    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    /// Use a caller-provided `reqwest::Client`. It keeps its own `User-Agent`; the
    /// provider adds no framework marker to it.
    pub fn http_client(mut self, client: reqwest::Client) -> Self {
        self.http_client = Some(client);
        self
    }

    /// Override the capability snapshot. Wins over the built-in model lookup table.
    pub fn with_capabilities(mut self, caps: ModelCapabilities) -> Self {
        self.capabilities_override = Some(caps);
        self
    }

    /// Choose the field that carries the output token limit on Chat
    /// Completions. The default is [`OutputLimitField::MaxTokens`]. OpenAI
    /// reasoning models refuse `max_tokens` on Chat Completions. The
    /// Responses backend ignores this value and sends `max_output_tokens`.
    pub fn output_limit_field(mut self, field: OutputLimitField) -> Self {
        self.output_limit_field = field;
        self
    }

    /// Set if OpenAI stores the response. Both backends send the value. The
    /// default sends no `store` field, so OpenAI applies the default of the
    /// API. The Responses API then stores the response.
    ///
    /// [`paigasus_helikon_core::ModelSettings::previous_response_id`] needs a
    /// stored response. Thus, do not use it with responses from a model that
    /// has `false` here.
    ///
    /// With `false` on the Responses backend, the provider also asks for the
    /// encrypted reasoning (`include: ["reasoning.encrypted_content"]`).
    pub fn store(mut self, store: bool) -> Self {
        self.store = Some(store);
        self
    }

    /// Set the reasoning effort. Both backends send the value. The default
    /// sends no effort, and the model uses its own default.
    ///
    /// Each model supports only some levels. OpenAI refuses the others with
    /// HTTP 400.
    ///
    /// On Chat Completions, `gpt-6-luna`, `gpt-6-sol` and the `gpt-5.6` models
    /// accept tools only with [`ReasoningEffort::None`]. Only then does
    /// [`capabilities()`](paigasus_helikon_core::Model::capabilities) report
    /// `tools`. The adapter compares the full id. For another id of these
    /// models, set this effort and also use [`Self::with_capabilities`].
    ///
    /// With a level other than [`ReasoningEffort::None`], OpenAI refuses
    /// `temperature` and `top_p` on GPT-6 models. This also applies if you set
    /// no effort and the default of the model is not `none`. The adapter sends
    /// them if the caller sets them.
    ///
    /// On the Responses API, a refused effort can cause a second request with
    /// no reasoning items, if the history has a reasoning item without
    /// encrypted content.
    pub fn reasoning_effort(mut self, effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// Resolve auth, validate base URL, look up capabilities, produce [`OpenAiModel`].
    pub fn build(self) -> Result<OpenAiModel, BuildError> {
        let api_key = match &self.auth {
            AuthSource::Env => {
                std::env::var("OPENAI_API_KEY").map_err(|_| BuildError::MissingApiKey)?
            }
            AuthSource::ApiKey(k) => k.clone(),
            AuthSource::Bearer(t) => t.clone(),
        };

        let mut config = OpenAIConfig::new().with_api_key(api_key);
        if let Some(BaseUrl(url)) = &self.base_url {
            reqwest::Url::parse(url).map_err(|e| BuildError::InvalidBaseUrl(e.to_string()))?;
            config = config.with_api_base(url);
        }
        if let Some(org) = &self.organization {
            config = config.with_org_id(org);
        }
        if let Some(project) = &self.project {
            config = config.with_project_id(project);
        }

        let caps = self.capabilities_override.unwrap_or_else(|| {
            capabilities::mask_for_backend(
                capabilities::lookup(&self.model_id),
                self.backend,
                &self.model_id,
                self.reasoning_effort,
            )
        });

        let http = self.http_client.unwrap_or_else(default_http_client);

        Ok(OpenAiModel::new(
            self.model_id,
            self.backend,
            http,
            config,
            caps,
            self.output_limit_field,
            self.provider_name,
            self.store,
            self.reasoning_effort,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paigasus_helikon_core::Model as _;
    use std::sync::Mutex;
    use std::sync::OnceLock;

    // Serialize env-mutating tests to prevent races.
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    fn env_lock() -> &'static Mutex<()> {
        ENV_LOCK.get_or_init(|| Mutex::new(()))
    }

    fn save_and_set_env_key(value: Option<&str>) -> Option<String> {
        let prev = std::env::var("OPENAI_API_KEY").ok();
        match value {
            Some(v) => std::env::set_var("OPENAI_API_KEY", v),
            None => std::env::remove_var("OPENAI_API_KEY"),
        }
        prev
    }
    fn restore_env_key(prev: Option<String>) {
        match prev {
            Some(v) => std::env::set_var("OPENAI_API_KEY", v),
            None => std::env::remove_var("OPENAI_API_KEY"),
        }
    }

    #[test]
    fn build_without_env_or_explicit_key_errors_missing_api_key() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env_key(None);
        let result = OpenAiModelBuilder::new("gpt-4o", Backend::Chat).build();
        restore_env_key(prev);
        assert!(matches!(result, Err(BuildError::MissingApiKey)));
    }

    #[test]
    fn build_with_explicit_api_key_succeeds() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env_key(None);
        let model = OpenAiModelBuilder::new("gpt-4o", Backend::Chat)
            .api_key("sk-test")
            .build()
            .expect("explicit api_key bypasses env lookup");
        restore_env_key(prev);
        assert!(model.capabilities().tools);
    }

    #[test]
    fn build_with_bearer_token_succeeds() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env_key(None);
        let model = OpenAiModelBuilder::new("gpt-4o", Backend::Chat)
            .bearer("eyJhbGciOi...")
            .build()
            .expect("bearer bypasses env lookup");
        restore_env_key(prev);
        assert!(model.capabilities().streaming);
    }

    #[test]
    fn build_reads_env_when_no_explicit_auth() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env_key(Some("sk-from-env"));
        let model = OpenAiModelBuilder::new("gpt-4o", Backend::Chat).build();
        restore_env_key(prev);
        assert!(model.is_ok());
    }

    #[test]
    fn invalid_base_url_returns_error() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env_key(Some("sk-x"));
        let err = OpenAiModelBuilder::new("gpt-4o", Backend::Chat)
            .base_url("not a url")
            .build()
            .unwrap_err();
        restore_env_key(prev);
        assert!(matches!(err, BuildError::InvalidBaseUrl(_)));
    }

    #[test]
    fn with_capabilities_override_wins_over_table_lookup() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env_key(Some("sk-x"));
        let custom = ModelCapabilities::empty();
        let model = OpenAiModelBuilder::new("gpt-4o", Backend::Chat)
            .with_capabilities(custom)
            .build()
            .unwrap();
        restore_env_key(prev);
        assert!(!model.capabilities().tools, "override should clear tools");
        assert!(!model.capabilities().vision, "override should clear vision");
    }

    #[test]
    fn responses_backend_preserves_reasoning_and_server_state_for_gpt6_luna() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env_key(Some("sk-x"));
        let model = OpenAiModelBuilder::new("gpt-6-luna", Backend::Responses)
            .build()
            .unwrap();
        restore_env_key(prev);
        assert!(model.capabilities().reasoning);
        assert!(model.capabilities().server_managed_state);
    }

    #[test]
    fn chat_backend_masks_reasoning_for_gpt6_luna() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env_key(Some("sk-x"));
        let model = OpenAiModelBuilder::new("gpt-6-luna", Backend::Chat)
            .build()
            .unwrap();
        restore_env_key(prev);
        assert!(!model.capabilities().reasoning);
        assert!(!model.capabilities().server_managed_state);
        assert!(!model.capabilities().tools);
    }

    #[test]
    fn effort_none_gives_gpt6_luna_tools_on_chat() {
        let model = OpenAiModel::chat("gpt-6-luna")
            .api_key("sk-test")
            .reasoning_effort(ReasoningEffort::None)
            .build()
            .unwrap();
        assert!(model.capabilities().tools);
    }

    #[test]
    fn the_last_reasoning_effort_wins() {
        let model = OpenAiModel::chat("gpt-6-luna")
            .api_key("sk-test")
            .reasoning_effort(ReasoningEffort::High)
            .reasoning_effort(ReasoningEffort::None)
            .build()
            .unwrap();
        assert_eq!(model.reasoning_effort, Some(ReasoningEffort::None));
    }

    #[test]
    fn with_capabilities_wins_over_the_effort() {
        let model = OpenAiModel::chat("gpt-6-luna")
            .api_key("sk-test")
            .with_capabilities(ModelCapabilities::empty())
            .reasoning_effort(ReasoningEffort::None)
            .build()
            .unwrap();
        assert!(!model.capabilities().tools);
    }

    #[test]
    fn builder_debug_redacts_the_key_and_the_bearer() {
        for (builder, secret) in [
            (
                OpenAiModel::chat("m").api_key("sk-test-SECRET-1"),
                "SECRET-1",
            ),
            (OpenAiModel::chat("m").bearer("tok-SECRET-2"), "SECRET-2"),
        ] {
            let out = format!("{builder:?}");
            assert!(out.contains("<redacted>"), "{out}");
            assert!(!out.contains(secret), "{out}");
        }
    }

    const VALID: &str =
        "http://SECRET-user:SECRET-pw@secret-host.example:4000/SECRET-path?key=SECRET-q";
    const BAD: &str =
        "http://SECRET-user:SECRET-pw@secret-host.example:notaport/SECRET-path?key=SECRET-q";

    fn assert_no_url_part(text: &str) {
        // `OpenAIConfig` writes the key as `SecretBox`. That is no part of a URL.
        let rest = text.replace("SecretBox", "").to_lowercase();
        assert!(!rest.contains("secret"), "{text}");
    }

    #[test]
    fn debug_of_builder_and_model_redacts_the_base_url() {
        let builder = OpenAiModel::chat("m").api_key("sk-test").base_url(VALID);
        let out = format!("{builder:?}");
        assert_no_url_part(&out);
        assert!(out.contains(r#"base_url: Some("<redacted>")"#), "{out}");
        let model = builder.build().unwrap();
        let out = format!("{model:?}");
        assert_no_url_part(&out);
        assert!(out.contains("<redacted>"), "{out}");
    }

    #[test]
    fn debug_of_model_shows_the_default_base_url() {
        let default = async_openai::config::OPENAI_API_BASE;
        let model = OpenAiModel::chat("m")
            .api_key("sk-test")
            .base_url(default)
            .build()
            .unwrap();
        let out = format!("{model:?}");
        assert!(out.contains("https://api.openai.com/v1"), "{out}");

        // Not a byte-for-byte match, so it is a caller value.
        let model = OpenAiModel::chat("m")
            .api_key("sk-test")
            .base_url(format!("{default}/"))
            .build()
            .unwrap();
        let out = format!("{model:?}");
        assert!(out.contains("<redacted>"), "{out}");
        assert!(!out.contains("api.openai.com"), "{out}");
    }

    /// `OpenAIConfig::new` reads `OPENAI_BASE_URL`, so the config can hold a
    /// caller URL when `base_url` is never called.
    #[test]
    fn debug_of_model_redacts_a_base_url_from_the_config() {
        let model = OpenAiModel::new(
            "m".to_owned(),
            Backend::Chat,
            default_http_client(),
            OpenAIConfig::new()
                .with_api_key("sk-test")
                .with_api_base(VALID),
            ModelCapabilities::empty(),
            OutputLimitField::default(),
            "openai".to_owned(),
            None,
            None,
        );
        let out = format!("{model:?}");
        assert_no_url_part(&out);
        assert!(out.contains("<redacted>"), "{out}");
    }

    /// A URL that fails to parse can still hold a secret.
    #[test]
    fn invalid_base_url_error_has_no_part_of_the_url() {
        for url in [
            "http://SECRET-user:SECRET-pw@host:notaport/v1",
            "http://user:SECRET/pw@host/v1",
            "http://user:SECRET@pw@[bad/v1",
            "//user:SECRET-pw@host",
            BAD,
        ] {
            let builder = OpenAiModel::chat("m").api_key("sk-test").base_url(url);
            let out = format!("{builder:?}");
            assert_no_url_part(&out);
            assert!(out.contains(r#"base_url: Some("<redacted>")"#), "{out}");
            let err = builder.build().expect_err(url);
            assert_no_url_part(&format!("{err} {err:?}"));
            assert!(err.to_string().starts_with("invalid base URL: "), "{err}");
        }
    }

    /// reqwest puts the URL in its error text. A URL with no scheme parses (the
    /// user name is read as the scheme), so `build` accepts it.
    #[tokio::test]
    async fn transport_error_from_invoke_has_no_base_url() {
        let model = OpenAiModel::chat("m")
            .api_key("sk-test")
            .base_url("user:SECRET@secret-host.example:4000/v1")
            .build()
            .unwrap();
        let request = paigasus_helikon_core::ModelRequest::default();
        let result = model
            .invoke(request, paigasus_helikon_core::CancellationToken::new())
            .await;
        let err = match result {
            Ok(mut stream) => futures_util::StreamExt::next(&mut stream)
                .await
                .expect("one item")
                .expect_err("the URL has no http scheme"),
            Err(e) => e,
        };
        assert!(
            matches!(err, paigasus_helikon_core::ModelError::Transport(_)),
            "{err:?}"
        );
        let out = format!("{err} {err:?}");
        assert_no_url_part(&out);
        assert!(
            out.contains("check that it starts with http:// or https://"),
            "{out}"
        );
    }

    #[test]
    fn model_debug_has_the_store_value() {
        let model = OpenAiModel::responses("m")
            .api_key("sk-test")
            .store(false)
            .build()
            .unwrap();
        let out = format!("{model:?}");
        assert!(out.contains("store: Some(false)"), "{out}");
    }

    #[test]
    fn model_debug_has_the_reasoning_effort() {
        let model = OpenAiModel::responses("m")
            .api_key("sk-test")
            .reasoning_effort(ReasoningEffort::High)
            .build()
            .unwrap();
        let out = format!("{model:?}");
        assert!(out.contains("reasoning_effort: Some(High)"), "{out}");
    }

    #[test]
    fn built_model_debug_has_no_key() {
        let model = OpenAiModel::chat("m")
            .api_key("sk-test-SECRET-3")
            .build()
            .unwrap();
        let out = format!("{model:?}");
        assert!(!out.contains("SECRET-3"), "{out}");
    }
}
