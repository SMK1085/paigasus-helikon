//! [`AnthropicModelBuilder`] — fluent constructor for [`crate::AnthropicModel`].

use paigasus_helikon_core::ModelCapabilities;
use reqwest::header::HeaderValue;
use reqwest::Url;
use std::fmt;

use crate::capabilities::{self, ModelEntry};
use crate::settings::{CacheStrategy, Effort, ExtendedThinking};

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const DEFAULT_ANTHROPIC_VERSION: &str = "2023-06-01";
/// The beta header that the `block_binding` request field needs.
pub(crate) const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

/// Construction-time errors. Runtime errors flow through
/// [`paigasus_helikon_core::ModelError`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BuildError {
    /// `ANTHROPIC_API_KEY` was unset and no explicit auth was supplied.
    #[error("ANTHROPIC_API_KEY not set in environment")]
    MissingApiKey,
    /// `base_url` failed to parse as a URL. The text is the parse failure and
    /// holds no part of the URL.
    #[error("invalid base URL: {0}")]
    InvalidBaseUrl(String),
    /// Explicit auth credential (api_key / bearer / `ANTHROPIC_API_KEY`)
    /// resolved to an empty (or whitespace-only) string.
    #[error("auth credential cannot be empty")]
    EmptyAuthCredential,
    /// The auth credential contains a byte that an HTTP header value cannot
    /// hold (for example a newline). The text does not contain the credential.
    #[error("auth credential contains a byte that is not valid in an HTTP header")]
    InvalidAuthCredential,
    /// `build()` had to make its own HTTP client, but no TLS crypto provider is
    /// available. With `rustls-aws-lc` off, `build()` needs either the
    /// `rustls-no-provider` feature plus an installed rustls process default,
    /// or a client passed with `http_client`. With both features off,
    /// `build()` always needs `http_client`.
    #[error("no TLS crypto provider: with `rustls-aws-lc` off, enable `rustls-no-provider` and install a rustls CryptoProvider before build(), or pass http_client()")]
    NoCryptoProvider,
    /// reqwest could not build the default HTTP client.
    #[error("cannot build the HTTP client: {0}")]
    HttpClient(String),
}

/// Make the default HTTP client. With `rustls-aws-lc` off, a rustls process
/// default must exist, or the call returns [`BuildError::NoCryptoProvider`].
fn default_http_client() -> Result<reqwest::Client, BuildError> {
    #[cfg(all(feature = "rustls-no-provider", not(feature = "rustls-aws-lc")))]
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        return Err(BuildError::NoCryptoProvider);
    }
    #[cfg(not(any(feature = "rustls-no-provider", feature = "rustls-aws-lc")))]
    return Err(BuildError::NoCryptoProvider);
    #[cfg(any(feature = "rustls-no-provider", feature = "rustls-aws-lc"))]
    {
        let mut client = reqwest::Client::builder()
            // Another crate can turn on `reqwest/native-tls`, and then the default backend is not rustls.
            .tls_backend_rustls();
        // The framework marker (see `paigasus_helikon_core::markers`).
        if let Some(user_agent) = paigasus_helikon_core::markers::user_agent() {
            client = client.user_agent(user_agent);
        }
        client
            .build()
            .map_err(|e| BuildError::HttpClient(e.to_string()))
    }
}

#[derive(Clone)]
enum AuthSource {
    Env,
    ApiKey(String),
    Bearer(String),
}

// Hand-written so that no credential reaches a `Debug` text.
impl fmt::Debug for AuthSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env => f.write_str("Env"),
            Self::ApiKey(_) => f
                .debug_tuple("ApiKey")
                .field(&format_args!("<redacted>"))
                .finish(),
            Self::Bearer(_) => f
                .debug_tuple("Bearer")
                .field(&format_args!("<redacted>"))
                .finish(),
        }
    }
}

/// Resolved configuration handed off to [`crate::AnthropicModel`].
#[derive(Clone)]
pub(crate) struct Config {
    pub(crate) model_id: String,
    pub(crate) base_url: String,
    pub(crate) auth_header: AuthHeader,
    pub(crate) anthropic_version: String,
    pub(crate) anthropic_beta: Option<String>,
    pub(crate) cache_strategy: CacheStrategy,
    pub(crate) native_tool_types: bool,
    pub(crate) extended_thinking: ExtendedThinking,
    pub(crate) effort: Option<Effort>,
    pub(crate) top_k: Option<u32>,
    pub(crate) max_output_default: u32,
    pub(crate) capabilities: ModelCapabilities,
    pub(crate) http: reqwest::Client,
}

// Hand-written so that no base URL of the caller reaches a `Debug` text. A base
// URL can hold a secret in its userinfo, path or query.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // No `..`, so that a new field does not compile until it is listed here.
        let Self {
            model_id,
            base_url,
            auth_header,
            anthropic_version,
            anthropic_beta,
            cache_strategy,
            native_tool_types,
            extended_thinking,
            effort,
            top_k,
            max_output_default,
            capabilities,
            http,
        } = self;
        let base_url = if base_url == DEFAULT_BASE_URL {
            DEFAULT_BASE_URL
        } else {
            "<redacted>"
        };
        f.debug_struct("Config")
            .field("model_id", model_id)
            .field("base_url", &base_url)
            .field("auth_header", auth_header)
            .field("anthropic_version", anthropic_version)
            .field("anthropic_beta", anthropic_beta)
            .field("cache_strategy", cache_strategy)
            .field("native_tool_types", native_tool_types)
            .field("extended_thinking", extended_thinking)
            .field("effort", effort)
            .field("top_k", top_k)
            .field("max_output_default", max_output_default)
            .field("capabilities", capabilities)
            .field("http", http)
            .finish()
    }
}

/// One of `x-api-key: <key>` or `authorization: Bearer <token>`. The value is
/// checked once in `build_config` and marked sensitive.
#[derive(Clone)]
pub(crate) enum AuthHeader {
    ApiKey(HeaderValue),
    Bearer(HeaderValue),
}

// Hand-written so that no credential reaches a `Debug` text.
impl fmt::Debug for AuthHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey(_) => f
                .debug_tuple("ApiKey")
                .field(&format_args!("<redacted>"))
                .finish(),
            Self::Bearer(_) => f
                .debug_tuple("Bearer")
                .field(&format_args!("<redacted>"))
                .finish(),
        }
    }
}

/// Make a sensitive header value, or fail without the credential in the error.
fn sensitive_value(text: &str) -> Result<HeaderValue, BuildError> {
    let mut v = HeaderValue::from_str(text).map_err(|_| BuildError::InvalidAuthCredential)?;
    v.set_sensitive(true);
    Ok(v)
}

/// A base URL of the caller. `Debug` does not show it.
#[derive(Clone)]
struct BaseUrl(String);

impl fmt::Debug for BaseUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt("<redacted>", f)
    }
}

/// Fluent builder for [`crate::AnthropicModel`].
#[derive(Debug, Clone)]
pub struct AnthropicModelBuilder {
    model_id: String,
    auth: AuthSource,
    base_url: Option<BaseUrl>,
    anthropic_version: Option<String>,
    beta_headers: Vec<String>,
    http_client: Option<reqwest::Client>,
    cache_strategy: CacheStrategy,
    native_tool_types: bool,
    extended_thinking: ExtendedThinking,
    effort: Option<Effort>,
    top_k: Option<u32>,
    capabilities_override: Option<ModelCapabilities>,
}

impl AnthropicModelBuilder {
    pub(crate) fn new(model_id: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            auth: AuthSource::Env,
            base_url: None,
            anthropic_version: None,
            beta_headers: Vec::new(),
            http_client: None,
            cache_strategy: CacheStrategy::None,
            native_tool_types: true,
            extended_thinking: ExtendedThinking::Disabled,
            effort: None,
            top_k: None,
            capabilities_override: None,
        }
    }

    /// Use the given API key. Last-set auth wins.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.auth = AuthSource::ApiKey(key.into());
        self
    }

    /// Use a pre-minted bearer token (Bedrock/Vertex proxy). Last-set auth wins.
    pub fn bearer(mut self, token: impl Into<String>) -> Self {
        self.auth = AuthSource::Bearer(token.into());
        self
    }

    /// Override the base URL. Default: `https://api.anthropic.com`.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(BaseUrl(url.into()));
        self
    }

    /// Override the `anthropic-version` header. Default: `"2023-06-01"`.
    pub fn anthropic_version(mut self, v: impl Into<String>) -> Self {
        self.anthropic_version = Some(v.into());
        self
    }

    /// Append a value to the `anthropic-beta` header. Multiple calls
    /// accumulate; rendered as a comma-separated list at `build()`.
    pub fn beta(mut self, header: impl Into<String>) -> Self {
        self.beta_headers.push(header.into());
        self
    }

    /// Use a caller-provided `reqwest::Client`. Under `rustls-no-provider`, a
    /// caller client skips the crypto-provider check.
    pub fn http_client(mut self, c: reqwest::Client) -> Self {
        self.http_client = Some(c);
        self
    }

    /// Prompt-caching strategy. Default: [`CacheStrategy::None`].
    pub fn cache_strategy(mut self, s: CacheStrategy) -> Self {
        self.cache_strategy = s;
        self
    }

    /// Send the Anthropic typed tool entry for a tool that declares a
    /// provider tool type for [`PROVIDER_ID`](crate::PROVIDER_ID). Default:
    /// `true`. Set `false` to always send the generic entry (name,
    /// description and input schema) and ignore declared provider types.
    pub fn native_tool_types(mut self, enabled: bool) -> Self {
        self.native_tool_types = enabled;
        self
    }

    /// Extended-thinking configuration. Default: [`ExtendedThinking::Disabled`].
    pub fn extended_thinking(mut self, t: ExtendedThinking) -> Self {
        self.extended_thinking = t;
        self
    }

    /// Effort level. Default: none. The provider then sends no effort and the
    /// model uses its own default.
    ///
    /// On some models, for example `claude-sonnet-5-5` with the default
    /// `medium`, adaptive thinking can skip thinking on a short task. A higher
    /// effort makes thinking more likely. Some models reject this field.
    pub fn effort(mut self, effort: Effort) -> Self {
        self.effort = Some(effort);
        self
    }

    /// Set the `top_k` sampling parameter. Anthropic-specific.
    pub fn top_k(mut self, k: u32) -> Self {
        self.top_k = Some(k);
        self
    }

    /// Override the capability snapshot. Wins over the built-in lookup.
    pub fn with_capabilities(mut self, c: ModelCapabilities) -> Self {
        self.capabilities_override = Some(c);
        self
    }

    /// Resolve auth, validate base URL, look up capabilities, materialize the
    /// internal [`Config`].
    pub(crate) fn build_config(self) -> Result<Config, BuildError> {
        let auth_header = match &self.auth {
            AuthSource::Env => {
                let key =
                    std::env::var("ANTHROPIC_API_KEY").map_err(|_| BuildError::MissingApiKey)?;
                if key.trim().is_empty() {
                    return Err(BuildError::EmptyAuthCredential);
                }
                AuthHeader::ApiKey(sensitive_value(&key)?)
            }
            AuthSource::ApiKey(k) => {
                if k.trim().is_empty() {
                    return Err(BuildError::EmptyAuthCredential);
                }
                AuthHeader::ApiKey(sensitive_value(k)?)
            }
            AuthSource::Bearer(t) => {
                if t.trim().is_empty() {
                    return Err(BuildError::EmptyAuthCredential);
                }
                AuthHeader::Bearer(sensitive_value(&format!("Bearer {t}"))?)
            }
        };

        let base_url = self
            .base_url
            .map_or_else(|| DEFAULT_BASE_URL.to_owned(), |u| u.0);
        Url::parse(&base_url).map_err(|e| BuildError::InvalidBaseUrl(e.to_string()))?;

        let entry: ModelEntry = capabilities::lookup(&self.model_id);
        let capabilities = self.capabilities_override.unwrap_or(entry.caps);

        let mut betas = self.beta_headers;
        if self.extended_thinking == ExtendedThinking::Adaptive {
            // Adaptive thinking sends `block_binding`. The API accepts that
            // field only with this beta header. Add it exactly once.
            let present = betas
                .iter()
                .flat_map(|h| h.split(','))
                .any(|b| b.trim() == THINKING_BINDING_BETA);
            if !present {
                betas.push(THINKING_BINDING_BETA.to_owned());
            }
        }
        let anthropic_beta = if betas.is_empty() {
            None
        } else {
            Some(betas.join(","))
        };

        let http = match self.http_client {
            Some(c) => c,
            None => default_http_client()?,
        };

        Ok(Config {
            model_id: self.model_id,
            base_url,
            auth_header,
            anthropic_version: self
                .anthropic_version
                .unwrap_or_else(|| DEFAULT_ANTHROPIC_VERSION.to_owned()),
            anthropic_beta,
            cache_strategy: self.cache_strategy,
            native_tool_types: self.native_tool_types,
            extended_thinking: self.extended_thinking,
            effort: self.effort,
            top_k: self.top_k,
            max_output_default: entry.max_output_default,
            capabilities,
            http,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    fn env_lock() -> &'static Mutex<()> {
        crate::test_support::install_crypto_provider();
        ENV_LOCK.get_or_init(|| Mutex::new(()))
    }

    fn save_and_set_env(value: Option<&str>) -> Option<String> {
        let prev = std::env::var("ANTHROPIC_API_KEY").ok();
        match value {
            Some(v) => std::env::set_var("ANTHROPIC_API_KEY", v),
            None => std::env::remove_var("ANTHROPIC_API_KEY"),
        }
        prev
    }
    fn restore_env(prev: Option<String>) {
        match prev {
            Some(v) => std::env::set_var("ANTHROPIC_API_KEY", v),
            None => std::env::remove_var("ANTHROPIC_API_KEY"),
        }
    }

    #[test]
    fn build_without_env_or_explicit_key_errors_missing_api_key() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(None);
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6").build_config();
        restore_env(prev);
        assert!(matches!(r, Err(BuildError::MissingApiKey)));
    }

    #[test]
    fn build_with_explicit_api_key_succeeds() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(None);
        let c = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
            .build_config()
            .unwrap();
        restore_env(prev);
        assert!(matches!(c.auth_header, AuthHeader::ApiKey(_)));
        assert_eq!(c.anthropic_version, "2023-06-01");
        assert_eq!(c.max_output_default, 32_768);
    }

    #[test]
    fn build_with_bearer_succeeds() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(None);
        let c = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .bearer("eyJhbGciOi...")
            .build_config()
            .unwrap();
        restore_env(prev);
        assert!(matches!(c.auth_header, AuthHeader::Bearer(_)));
    }

    #[test]
    fn build_reads_env_when_no_explicit_auth() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-from-env"));
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6").build_config();
        restore_env(prev);
        assert!(r.is_ok());
    }

    #[test]
    fn invalid_base_url_errors() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-x"));
        let err = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .base_url("not a url")
            .build_config()
            .unwrap_err();
        restore_env(prev);
        assert!(matches!(err, BuildError::InvalidBaseUrl(_)));
    }

    #[test]
    fn multiple_beta_calls_accumulate_into_comma_list() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-x"));
        let c = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .beta("prompt-caching-2024-07-31")
            .beta("max-tokens-3-5-sonnet-2024-07-15")
            .build_config()
            .unwrap();
        restore_env(prev);
        assert_eq!(
            c.anthropic_beta.as_deref(),
            Some("prompt-caching-2024-07-31,max-tokens-3-5-sonnet-2024-07-15"),
        );
    }

    fn beta_of(t: ExtendedThinking, user: &[&str]) -> Option<String> {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-x"));
        let mut b = AnthropicModelBuilder::new("claude-sonnet-5-5").extended_thinking(t);
        for u in user {
            b = b.beta(*u);
        }
        let c = b.build_config().unwrap();
        restore_env(prev);
        c.anthropic_beta
    }

    #[test]
    fn adaptive_adds_binding_beta_once() {
        assert_eq!(
            beta_of(ExtendedThinking::Adaptive, &[]).as_deref(),
            Some("thinking-binding-controls-2026-08-01"),
        );
    }

    #[test]
    fn adaptive_does_not_duplicate_user_binding_beta() {
        assert_eq!(
            beta_of(
                ExtendedThinking::Adaptive,
                &["thinking-binding-controls-2026-08-01"]
            )
            .as_deref(),
            Some("thinking-binding-controls-2026-08-01"),
        );
        assert_eq!(
            beta_of(
                ExtendedThinking::Adaptive,
                &["a-beta,thinking-binding-controls-2026-08-01"]
            )
            .as_deref(),
            Some("a-beta,thinking-binding-controls-2026-08-01"),
        );
    }

    #[test]
    fn adaptive_joins_binding_beta_with_user_betas() {
        assert_eq!(
            beta_of(ExtendedThinking::Adaptive, &["a-beta", "b-beta"]).as_deref(),
            Some("a-beta,b-beta,thinking-binding-controls-2026-08-01"),
        );
    }

    #[test]
    fn enabled_and_disabled_add_no_binding_beta() {
        assert!(beta_of(
            ExtendedThinking::Enabled {
                budget_tokens: 2048
            },
            &[]
        )
        .is_none());
        assert!(beta_of(ExtendedThinking::Disabled, &[]).is_none());
        assert_eq!(
            beta_of(ExtendedThinking::Disabled, &["a-beta"]).as_deref(),
            Some("a-beta"),
        );
    }

    #[test]
    fn no_beta_calls_yields_no_header() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-x"));
        let c = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .build_config()
            .unwrap();
        restore_env(prev);
        assert!(c.anthropic_beta.is_none());
    }

    #[test]
    fn capability_override_wins_over_lookup() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-x"));
        let custom = ModelCapabilities::empty();
        let c = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .with_capabilities(custom)
            .build_config()
            .unwrap();
        restore_env(prev);
        assert!(!c.capabilities.tools, "override clears tools");
        assert!(!c.capabilities.prompt_caching);
    }

    #[test]
    fn sonnet_5_5_uses_its_known_row() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-x"));
        let c = AnthropicModelBuilder::new("claude-sonnet-5-5")
            .build_config()
            .unwrap();
        restore_env(prev);
        assert_eq!(c.max_output_default, 32_768);
    }

    #[test]
    fn unknown_model_uses_conservative_max_output_default() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-x"));
        let c = AnthropicModelBuilder::new("claude-mystery-9000")
            .build_config()
            .unwrap();
        restore_env(prev);
        assert_eq!(c.max_output_default, 4096);
    }

    #[test]
    fn empty_explicit_api_key_errors_empty_auth_credential() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(None);
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("")
            .build_config();
        restore_env(prev);
        assert!(matches!(r, Err(BuildError::EmptyAuthCredential)));
    }

    #[test]
    fn whitespace_only_bearer_errors_empty_auth_credential() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(None);
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .bearer("   \t  ")
            .build_config();
        restore_env(prev);
        assert!(matches!(r, Err(BuildError::EmptyAuthCredential)));
    }

    #[test]
    fn empty_env_api_key_errors_empty_auth_credential() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some(""));
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6").build_config();
        restore_env(prev);
        assert!(matches!(r, Err(BuildError::EmptyAuthCredential)));
    }

    #[test]
    fn debug_of_builder_redacts_api_key() {
        let _g = env_lock().lock().unwrap();
        let text = format!(
            "{:?}",
            AnthropicModelBuilder::new("claude-sonnet-4-6").api_key("sk-secret-868")
        );
        assert!(!text.contains("sk-secret-868"), "{text}");
        assert!(text.contains("ApiKey(<redacted>)"), "{text}");
    }

    #[test]
    fn debug_of_builder_redacts_bearer() {
        let _g = env_lock().lock().unwrap();
        let text = format!(
            "{:?}",
            AnthropicModelBuilder::new("claude-sonnet-4-6").bearer("tok-secret-868")
        );
        assert!(!text.contains("tok-secret-868"), "{text}");
        assert!(text.contains("Bearer(<redacted>)"), "{text}");
    }

    #[test]
    fn debug_of_config_redacts_key() {
        let _g = env_lock().lock().unwrap();
        let cfg = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-secret-868")
            .build_config()
            .unwrap();
        let text = format!("{cfg:?}");
        assert!(!text.contains("sk-secret-868"), "{text}");
    }

    #[test]
    fn api_key_with_newline_errors_invalid_auth_credential() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(None);
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-a\nb")
            .build_config();
        restore_env(prev);
        assert!(matches!(r, Err(BuildError::InvalidAuthCredential)));
    }

    #[test]
    fn bearer_with_nul_errors_invalid_auth_credential() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(None);
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .bearer("tok\0x")
            .build_config();
        restore_env(prev);
        assert!(matches!(r, Err(BuildError::InvalidAuthCredential)));
    }

    #[test]
    fn env_key_with_carriage_return_errors_invalid_auth_credential() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(Some("sk-env\rx"));
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6").build_config();
        restore_env(prev);
        assert!(matches!(r, Err(BuildError::InvalidAuthCredential)));
    }

    #[test]
    fn invalid_auth_credential_text_has_no_key() {
        let _g = env_lock().lock().unwrap();
        let prev = save_and_set_env(None);
        let r = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-secret\n868")
            .build_config();
        restore_env(prev);
        let err = r.expect_err("expected an error");
        assert!(!format!("{err}").contains("sk-secret"));
        assert!(!format!("{err:?}").contains("sk-secret"));
    }

    const VALID: &str =
        "http://SECRET-user:SECRET-pw@secret-host.example:4000/SECRET-path?key=SECRET-q";
    const BAD: &str =
        "http://SECRET-user:SECRET-pw@secret-host.example:notaport/SECRET-path?key=SECRET-q";

    fn with_base_url(url: &str) -> AnthropicModelBuilder {
        crate::test_support::install_crypto_provider();
        AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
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
        assert!(err.to_string().starts_with("invalid base URL: "), "{err}");
    }

    #[test]
    fn debug_of_builder_redacts_the_base_url() {
        let text = format!("{:?}", with_base_url(VALID));
        assert_no_url_part(&text);
        assert!(text.contains(r#"base_url: Some("<redacted>")"#), "{text}");
    }

    #[test]
    fn debug_of_config_redacts_a_custom_base_url() {
        let cfg = with_base_url(VALID).build_config().unwrap();
        let text = format!("{cfg:?}");
        assert_no_url_part(&text);
        assert!(text.contains(r#"base_url: "<redacted>""#), "{text}");

        let model = with_base_url(VALID).build().unwrap();
        let text = format!("{model:?}");
        assert_no_url_part(&text);
        assert!(text.contains(r#"base_url: "<redacted>""#), "{text}");
    }

    #[test]
    fn debug_of_config_shows_the_default_base_url() {
        crate::test_support::install_crypto_provider();
        let cfg = AnthropicModelBuilder::new("claude-sonnet-4-6")
            .api_key("sk-test")
            .build_config()
            .unwrap();
        let text = format!("{cfg:?}");
        assert!(
            text.contains(r#"base_url: "https://api.anthropic.com""#),
            "{text}"
        );

        // Not a byte-for-byte match, so it is a caller value.
        let cfg = with_base_url("https://api.anthropic.com/")
            .build_config()
            .unwrap();
        let text = format!("{cfg:?}");
        assert!(text.contains(r#"base_url: "<redacted>""#), "{text}");
        assert!(!text.contains("api.anthropic.com"), "{text}");
    }
}
