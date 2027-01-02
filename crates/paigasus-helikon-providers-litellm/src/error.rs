//! Map LiteLLM HTTP errors onto core [`ModelError`] variants.
//!
//! The envelope is `{"error": {"message", "type", "param", "code"}}`, but two
//! of those fields do not mean what the OpenAI-shaped name suggests, measured
//! against LiteLLM 1.97.0:
//!
//! - **`code` is the HTTP status restated as a string** (`"400"`, `"429"`,
//!   `"500"`) — never a semantic identifier. Matching it against
//!   `"context_length_exceeded"` would never fire.
//! - **`type` is frequently `null`, and sometimes the literal string
//!   `"None"`.**
//!
//! Two more fields carry account-limit signals, measured against LiteLLM
//! 1.112.3. `error.provider_specific_fields.code` holds the upstream
//! provider's own code, for example `insufficient_quota`, on an HTTP 429 and
//! on an in-band frame whose `code` is `"500"`. A spent virtual key gives
//! HTTP 422 with `type` `budget_exceeded`. Both give `QuotaExceeded`.
//!
//! The dependable signal is the LiteLLM exception class name, which is
//! prefixed onto `message` (`"litellm.ContextWindowExceededError: …"`).

use paigasus_helikon_core::ModelError;

/// Treat LiteLLM's stringified `"None"` as absent.
pub(crate) fn normalise_type(raw: Option<&str>) -> Option<&str> {
    raw.filter(|t| !t.is_empty() && *t != "None" && *t != "null")
}

/// Does this message indicate a context-window overflow?
///
/// The `ContextWindowExceededError` class-name check is a stable token (the
/// literal LiteLLM/Python exception class name, always class-name-prefixed
/// onto `message` per the module doc) and applies unconditionally. The
/// remaining checks are unanchored prose substring matches — they must only
/// run against a genuinely parsed `error.message` field
/// (`is_parsed_error_message`), never against `error_from_body`'s
/// whole-response-body fallback (used when the response carries no `error`
/// key at all). Without that gate, an unrelated 4xx whose body happens to
/// echo caller-supplied text containing e.g. "context window" (a prompt
/// discussing window sizing, verbatim in an echoed-request error) would
/// misclassify as the specific, non-retryable `ContextLengthExceeded`.
fn is_context_overflow(message: &str, is_parsed_error_message: bool) -> bool {
    if message.contains("ContextWindowExceededError") {
        return true;
    }
    if !is_parsed_error_message {
        return false;
    }
    let lc = message.to_ascii_lowercase();
    lc.contains("context_window_exceeded")
        || lc.contains("context_length_exceeded")
        || (lc.contains("maximum context length") || lc.contains("context window"))
}

/// Account-limit codes that an upstream provider reports in
/// `error.provider_specific_fields.code`. Each one means the account cannot
/// pay for the call, so a retry cannot succeed.
const ACCOUNT_LIMIT_CODES: [&str; 3] = [
    "insufficient_quota",
    "billing_not_active",
    "billing_hard_limit_reached",
];

/// Does this error indicate budget exhaustion rather than throttling?
///
/// The `type` check is a stable token. The message checks are prose matches,
/// so they only run against a parsed `error.message`
/// (`is_parsed_error_message`), never against the whole-body fallback.
fn is_budget_exhaustion(
    err_type: Option<&str>,
    message: &str,
    is_parsed_error_message: bool,
) -> bool {
    let t = err_type.unwrap_or("").to_ascii_lowercase();
    if t.contains("budget") {
        return true;
    }
    if !is_parsed_error_message {
        return false;
    }
    let lc = message.to_ascii_lowercase();
    lc.contains("budgetexceeded") || lc.contains("budget has been exceeded")
}

/// Classify a LiteLLM error response.
///
/// Rules are evaluated top-down; the context-overflow check is deliberately
/// **first** and not gated on status, because its measured status is 400 and
/// keying it off a status would collide with every other 400.
///
/// Two rules give `QuotaExceeded` and come before every status rule:
///
/// - `upstream_code` (`error.provider_specific_fields.code`) is one of
///   [`ACCOUNT_LIMIT_CODES`]. LiteLLM 1.112.3 sends this code with status 429
///   for an HTTP error and with `code` `"500"` for an in-band error frame, so
///   the rule cannot depend on the status.
/// - A budget signal (see [`is_budget_exhaustion`]) at a status from 400 to
///   499. LiteLLM sends a spent virtual key as 422 with type
///   `budget_exceeded`.
///
/// No rule matches status 429 alone, so a plain rate limit stays `RateLimited`.
///
/// `is_parsed_error_message` is `true` when `message` came from a genuine
/// parsed `error.message` field, and `false` when it came from
/// `error_from_body`'s whole-response-body fallback (no `error` key at all),
/// or from the text of a body that was not read (`error body not read ...`).
/// See [`is_context_overflow`] for why that distinction matters.
pub(crate) fn classify(
    status: u16,
    code: Option<&str>,
    err_type: Option<&str>,
    upstream_code: Option<&str>,
    message: &str,
    is_parsed_error_message: bool,
    retry_after_ms: Option<u64>,
) -> ModelError {
    let err_type = normalise_type(err_type);

    if is_context_overflow(message, is_parsed_error_message) {
        return ModelError::ContextLengthExceeded;
    }

    if upstream_code.is_some_and(|c| ACCOUNT_LIMIT_CODES.contains(&c))
        || ((400..=499).contains(&status)
            && is_budget_exhaustion(err_type, message, is_parsed_error_message))
    {
        return ModelError::QuotaExceeded {
            message: message.to_owned(),
        };
    }

    match status {
        429 => ModelError::RateLimited { retry_after_ms },
        500 | 502 | 503 | 504 => ModelError::Unavailable,
        401 | 403 => ModelError::Refused {
            reason: message.to_owned(),
        },
        _ if matches!(
            err_type,
            Some("content_policy_violation") | Some("no_db_connection")
        ) =>
        {
            ModelError::Refused {
                reason: message.to_owned(),
            }
        }
        _ => ModelError::Other(anyhow::anyhow!(
            "litellm http {status}{}: {message}",
            code.map(|c| format!(" (code {c})")).unwrap_or_default()
        )),
    }
}

/// Parse `Retry-After` as whole seconds.
///
/// The HTTP-date form yields `None` — `RateLimited::retry_after_ms` is already
/// `Option`, so callers must handle absence regardless.
pub(crate) fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|s| s.saturating_mul(1000))
}

/// Make a `Transport` error from a reqwest error. The text holds no URL.
///
/// The Anthropic, Gemini and OpenAI crates each have a copy of this function. Keep the texts the same in all four.
pub(crate) fn transport_error(e: reqwest::Error) -> ModelError {
    // Read the category first, because `without_url` consumes the error.
    let category = if e.is_builder() {
        Some("the request could not be built; if base_url is set, check that it starts with http:// or https://")
    } else if e.is_timeout() {
        Some("timeout")
    } else if e.is_connect() {
        Some("connection error")
    } else {
        None
    };
    let mut text = e.without_url().to_string();
    if let Some(category) = category {
        text.push_str(": ");
        text.push_str(category);
    }
    ModelError::Transport(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_string_and_null_types_both_normalise_to_none() {
        assert_eq!(normalise_type(Some("None")), None);
        assert_eq!(normalise_type(None), None);
        assert_eq!(
            normalise_type(Some("throttling_error")),
            Some("throttling_error")
        );
    }

    #[test]
    fn context_window_exceeded_is_detected_by_class_name() {
        // Captured from LiteLLM 1.97.0: status 400, code "400", type null.
        let m = "litellm.ContextWindowExceededError: litellm.BadRequestError: \
                 this is a mock context window exceeded error";
        assert!(matches!(
            classify(400, Some("400"), None, None, m, true, None),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn context_length_exceeded_prose_fallback_still_works() {
        let m = "This model's maximum context length is 8192 tokens";
        assert!(matches!(
            classify(400, Some("400"), None, None, m, true, None),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn context_overflow_check_is_not_gated_on_status() {
        // Not a realistic wire shape — the proxy was never observed to send
        // this class name on a 500. This test exists purely to pin the
        // ordering invariant: the context-overflow check runs before the
        // status match, so it must fire even on a status (500) that the
        // match would otherwise claim for `Unavailable`. A regression that
        // moved the check inside the match as `400 if is_context_overflow(..)`
        // would pass every other test here unchanged, since 400 is the only
        // status exercised elsewhere.
        let m = "litellm.ContextWindowExceededError: litellm.BadRequestError: \
                 this is a mock context window exceeded error";
        assert!(matches!(
            classify(500, Some("500"), None, None, m, true, None),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn rate_limit_maps_with_retry_after() {
        let m = "litellm.RateLimitError: this is a mock rate limit error";
        match classify(
            429,
            Some("429"),
            Some("throttling_error"),
            None,
            m,
            true,
            Some(1500),
        ) {
            ModelError::RateLimited { retry_after_ms } => assert_eq!(retry_after_ms, Some(1500)),
            other => panic!("expected RateLimited, got {other:?}"),
        }
    }

    #[test]
    fn budget_exhaustion_429_is_quota_exceeded() {
        // A retry loop would burn its whole budget against a limit that will
        // never clear.
        let m = "litellm.BudgetExceededError: Budget has been exceeded for key";
        assert!(matches!(
            classify(
                429,
                Some("429"),
                Some("budget_exceeded"),
                None,
                m,
                true,
                Some(1000)
            ),
            ModelError::QuotaExceeded { .. }
        ));
    }

    #[test]
    fn budget_type_gives_quota_exceeded_at_any_4xx() {
        // Captured from LiteLLM 1.112.3: a spent virtual key gives 422.
        let m = "Budget has been exceeded! Key=key (sk-...e1HA)";
        for status in [400, 401, 403, 422, 429] {
            assert!(
                matches!(
                    classify(
                        status,
                        Some(&status.to_string()),
                        Some("budget_exceeded"),
                        None,
                        m,
                        true,
                        None
                    ),
                    ModelError::QuotaExceeded { .. }
                ),
                "status {status} must map to QuotaExceeded"
            );
        }
    }

    #[test]
    fn budget_type_does_not_count_outside_4xx() {
        assert!(!matches!(
            classify(
                500,
                Some("500"),
                Some("budget_exceeded"),
                None,
                "x",
                true,
                None
            ),
            ModelError::QuotaExceeded { .. }
        ));
    }

    #[test]
    fn budget_message_only_counts_when_parsed() {
        let m = "Budget has been exceeded";
        assert!(!matches!(
            classify(400, None, None, None, m, false, None),
            ModelError::QuotaExceeded { .. }
        ));
        assert!(matches!(
            classify(400, None, None, None, m, true, None),
            ModelError::QuotaExceeded { .. }
        ));
    }

    #[test]
    fn upstream_account_limit_code_gives_quota_exceeded() {
        let m = "litellm.RateLimitError: RateLimitError: OpenAIException - You exceeded your current quota";
        for code in ACCOUNT_LIMIT_CODES {
            assert!(
                matches!(
                    classify(
                        429,
                        Some("429"),
                        Some("throttling_error"),
                        Some(code),
                        m,
                        true,
                        None
                    ),
                    ModelError::QuotaExceeded { .. }
                ),
                "code {code} must map to QuotaExceeded"
            );
        }
    }

    #[test]
    fn upstream_account_limit_code_wins_over_a_500_status() {
        // Captured in-band frame: `code` is "500", the upstream code is the
        // account limit. The rule must run before the status rules.
        assert!(matches!(
            classify(
                500,
                Some("500"),
                Some("internal_server_error"),
                Some("insufficient_quota"),
                "litellm.APIConnectionError: quota",
                true,
                None
            ),
            ModelError::QuotaExceeded { .. }
        ));
    }

    #[test]
    fn rate_limit_message_with_quota_word_stays_rate_limited() {
        let m = "litellm.RateLimitError: quota of requests per minute reached";
        assert!(matches!(
            classify(
                429,
                Some("429"),
                Some("throttling_error"),
                Some("rate_limit_exceeded"),
                m,
                true,
                None
            ),
            ModelError::RateLimited { .. }
        ));
    }

    #[test]
    fn five_hundred_is_unavailable_not_other() {
        // `Other` is not retryable under runtime-tokio's RetryPolicy, and 500
        // is the single most common transient proxy failure.
        let m = "litellm.InternalServerError: this is a mock internal server error";
        for status in [500, 502, 503, 504] {
            assert!(
                matches!(
                    classify(status, Some("500"), None, None, m, true, None),
                    ModelError::Unavailable
                ),
                "status {status} must map to Unavailable"
            );
        }
    }

    #[test]
    fn auth_failures_are_refused() {
        assert!(matches!(
            classify(401, Some("401"), None, None, "invalid key", true, None),
            ModelError::Refused { .. }
        ));
        assert!(matches!(
            classify(403, Some("403"), None, None, "forbidden", true, None),
            ModelError::Refused { .. }
        ));
    }

    #[test]
    fn db_less_bad_key_400_is_refused_not_other() {
        // Measured: a wrong virtual key on a DB-less deployment returns 400
        // with type `no_db_connection`, not 401.
        assert!(matches!(
            classify(
                400,
                Some("400"),
                Some("no_db_connection"),
                None,
                "No connected db.",
                true,
                None
            ),
            ModelError::Refused { .. }
        ));
    }

    #[test]
    fn content_policy_is_refused() {
        assert!(matches!(
            classify(
                400,
                Some("400"),
                Some("content_policy_violation"),
                None,
                "blocked",
                true,
                None
            ),
            ModelError::Refused { .. }
        ));
    }

    #[test]
    fn unknown_model_400_falls_through_to_other() {
        let m = "/chat/completions: Invalid model name passed in model=does-not-exist";
        match classify(400, Some("400"), Some("None"), None, m, true, None) {
            ModelError::Other(e) => assert!(e.to_string().contains("does-not-exist")),
            other => panic!("expected Other, got {other:?}"),
        }
    }

    #[test]
    fn context_overflow_prose_match_only_applies_to_a_parsed_error_message() {
        // An unrelated failure whose fallback body happens to echo
        // caller-supplied text containing "context window" must NOT
        // misclassify as ContextLengthExceeded — the prose arms only apply
        // to a genuinely parsed `error.message` field, never to
        // `error_from_body`'s whole-body fallback.
        let m = "Your request was rejected: the prompt discusses expanding the \
                 context window of the office (content-type: application/json)";
        assert!(!matches!(
            classify(400, None, None, None, m, false, None),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn context_overflow_class_name_still_applies_even_to_the_fallback_body() {
        // The class-name token is stable (a Python exception class name), so
        // it stays active regardless of whether `message` is a parsed
        // `error.message` or the whole-body fallback.
        let m = "litellm.ContextWindowExceededError: some body echoed verbatim";
        assert!(matches!(
            classify(400, None, None, None, m, false, None),
            ModelError::ContextLengthExceeded
        ));
    }

    #[test]
    fn retry_after_seconds_header_parses() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("retry-after", "3".parse().unwrap());
        assert_eq!(parse_retry_after_ms(&h), Some(3000));
    }

    #[test]
    fn retry_after_http_date_yields_none() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(
            "retry-after",
            "Wed, 21 Oct 2026 07:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(parse_retry_after_ms(&h), None);
    }

    #[test]
    fn absent_retry_after_yields_none() {
        assert_eq!(
            parse_retry_after_ms(&reqwest::header::HeaderMap::new()),
            None
        );
    }

    #[tokio::test]
    async fn transport_error_has_no_url_and_names_a_builder_error() {
        // No scheme: the user name is read as the scheme.
        let e = reqwest::Client::new()
            .post("user:SECRET@secret-host.example:4000/v1")
            .send()
            .await
            .unwrap_err();
        let out = transport_error(e).to_string();
        assert!(!out.to_lowercase().contains("secret"), "{out}");
        assert!(!out.contains("for url"), "{out}");
        assert!(
            out.contains("check that it starts with http:// or https://"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn transport_error_names_a_connection_error() {
        // Port 1, not a dropped port: a parallel test's server can reuse a freed one.
        let e = reqwest::Client::new()
            .post("http://127.0.0.1:1/SECRET-path")
            .send()
            .await
            .unwrap_err();
        let out = transport_error(e).to_string();
        assert!(!out.to_lowercase().contains("secret"), "{out}");
        assert!(!out.contains("for url"), "{out}");
        assert!(!out.contains("127.0.0.1"), "{out}");
        assert!(out.contains("connection error"), "{out}");
    }

    #[tokio::test]
    async fn transport_error_names_a_timeout() {
        // The listener stays open and never accepts, so no response comes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/SECRET-path", listener.local_addr().unwrap());
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(50))
            .build()
            .unwrap();
        let e = client.post(url).send().await.unwrap_err();
        let out = transport_error(e).to_string();
        assert!(out.contains("timeout"), "{out}");
        assert!(!out.contains("connection error"), "{out}");
        assert!(!out.to_lowercase().contains("secret"), "{out}");
        assert!(!out.contains("for url"), "{out}");
        assert!(!out.contains("127.0.0.1"), "{out}");
    }
}
