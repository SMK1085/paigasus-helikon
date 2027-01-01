# SMA-544 LiteLLM Provider Hardening Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stop the LiteLLM provider from putting any part of a base URL into an error or the builder's `Debug` output, and close two test-hygiene gaps.

**Architecture:** `transport::UrlError` becomes an enum whose `reason()` returns a `&'static str`; `build()` stores that reason in `BuildError::InvalidBaseUrl`. `is_secret_header` reads two shared constants. Tests that do not hold `env_lock()` set an explicit key.

**Tech Stack:** Rust, `reqwest::Url`, `thiserror`. No new dependency.

**Spec:** `docs/superpowers/specs/2027-01-01-sma-544-litellm-hardening-design.md`

## Global Constraints

- All paths are under `crates/paigasus-helikon-providers-litellm/`.
- `BuildError::InvalidBaseUrl(String)` keeps its type. The `Display` prefix stays `invalid base URL:`.
- No new public API, no new dependency, no version edit in any `Cargo.toml`.
- No change to which base URLs are accepted.
- Commit format: `<type>(providers-litellm): SMA-544 <lowercase message>`, ending with the line `Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>`.
- Before each commit: `cargo fmt --all` and `cargo clippy -p paigasus-helikon-providers-litellm --all-features --all-targets -- -D warnings` must be clean.
- Test command for the crate: `cargo test -p paigasus-helikon-providers-litellm --all-features`.

## Review Focus

- A base URL with a fragment and a token (`http://gw/x#token`): the error must not contain `token`. Covered in Task 1.
- A scheme-less value that is only a key and a host (`sk-live@gw`): the error must not contain `sk-live`. Covered in Task 1.
- A valid endpoint with userinfo (`http://admin:s3cret@gw:4000`): the built model's `Debug` must still show the host `gw:4000` and no password, so that failing closed did not hide valid endpoints. Covered in Task 1.
- A builder with no base URL: its `Debug` must show `None`, not `<redacted>`. Covered in Task 1.
- A secret header name in mixed case with a prefix match (`X-LiteLLM-Key-Alt`): must be redacted. Covered in Task 2.

---

### Task 1: Fixed-reason `InvalidBaseUrl` and redacted builder `Debug`

**Files:**

- Modify: `src/transport.rs` (`UrlError`, `normalise_endpoint`, tests)
- Modify: `src/builder.rs` (`redact_endpoint`, `BuildError::InvalidBaseUrl` doc, `LiteLlmModelBuilder`'s `Debug`, `build()`, tests)
- Modify: `CHANGELOG.md`

**Interfaces:**

- Produces, in `src/transport.rs`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UrlError { Unparseable, UnsupportedScheme, QueryOrFragment }

impl UrlError {
    pub(crate) fn reason(self) -> &'static str;
}
```

Reason text, exact:

| Variant | Text |
| -- | -- |
| `Unparseable` | `not a valid URL` |
| `UnsupportedScheme` | `it must start with http:// or https://` |
| `QueryOrFragment` | `a query string or fragment is not allowed` |

- [ ] **Step 1: Write the failing tests in `src/transport.rs`**

```rust
#[test]
fn each_rejection_has_its_own_reason() {
    assert_eq!(norm("not a url").unwrap_err(), UrlError::Unparseable);
    assert_eq!(norm("http://gw:notaport").unwrap_err(), UrlError::Unparseable);
    assert_eq!(norm("localhost:4000").unwrap_err(), UrlError::UnsupportedScheme);
    assert_eq!(norm("ftp://gw").unwrap_err(), UrlError::UnsupportedScheme);
    assert_eq!(norm("http://gw/x?k=1").unwrap_err(), UrlError::QueryOrFragment);
    assert_eq!(norm("http://gw/x#f").unwrap_err(), UrlError::QueryOrFragment);
}

#[test]
fn reason_text_is_fixed() {
    assert_eq!(UrlError::Unparseable.reason(), "not a valid URL");
    assert_eq!(UrlError::UnsupportedScheme.reason(), "it must start with http:// or https://");
    assert_eq!(UrlError::QueryOrFragment.reason(), "a query string or fragment is not allowed");
}
```

- [ ] **Step 2: Write the failing tests in `src/builder.rs`**

All take `env_lock()` and call `clear_env()` first, like their neighbours.

```rust
#[test]
fn invalid_base_url_error_never_contains_the_input() {
    // (input, exact message)
    let cases = [
        ("admin:s3cret@gw:4000", "invalid base URL: it must start with http:// or https://"),
        // No colon, so no scheme: `Url::parse` fails.
        ("sk-live@gw", "invalid base URL: not a valid URL"),
        ("http://admin:s3cret@gw:notaport", "invalid base URL: not a valid URL"),
        ("http://gw:4000/x?api_key=sk-live", "invalid base URL: a query string or fragment is not allowed"),
        ("http://gw/x#sk-live", "invalid base URL: a query string or fragment is not allowed"),
    ];
    for (input, expected) in cases {
        let err = b().base_url(input).build().unwrap_err();
        assert_eq!(err.to_string(), expected, "input: {input}");
        let dbg = format!("{err:?}");
        for part in ["admin", "s3cret", "gw", "sk-live"] {
            assert!(!dbg.contains(part), "`{part}` leaked into {dbg}");
        }
    }
}

#[test]
fn redact_endpoint_fails_closed() {
    assert_eq!(redact_endpoint("not a url"), "<redacted>");
    assert_eq!(redact_endpoint("admin:s3cret@gw:4000"), "<redacted>");
}

#[test]
fn builder_debug_never_contains_the_base_url() {
    let dbg = format!("{:?}", b().base_url("http://admin:s3cret@gw:4000/x?k=sk-live"));
    for part in ["admin", "s3cret", "gw", "sk-live"] {
        assert!(!dbg.contains(part), "`{part}` leaked into {dbg}");
    }
    assert!(dbg.contains("<redacted>"));
    assert!(format!("{:?}", b()).contains("base_url: None"));
}
```

Also extend the existing `debug_output_redacts_endpoint_userinfo_and_extra_body_values` with one assertion that the model's `Debug` still contains the endpoint's host and port, if it does not already assert that.

- [ ] **Step 3: Run the tests and see them fail**

Run: `cargo test -p paigasus-helikon-providers-litellm --all-features --lib`
Expected: compile errors for the `UrlError` variants and `reason`.

- [ ] **Step 4: Implement**

- `src/transport.rs`: the enum and `reason()` above; `normalise_endpoint` returns the matching variant at each of its four error sites. The `path_segments_mut` failure maps to `Unparseable`; add a one-line comment that it cannot be reached after the scheme check. Update the doc comment on `UrlError`.
- `src/builder.rs`, `build()`: `.map_err(|e| BuildError::InvalidBaseUrl(e.reason().to_owned()))`.
- `src/builder.rs`, `redact_endpoint`: return `"<redacted>"` when the string does not parse or when either setter returns `Err`. Cut its doc comment down: it has one caller, `Config`'s `Debug`, which passes a normalised endpoint.
- `src/builder.rs`, `LiteLlmModelBuilder`'s `Debug`: `.field("base_url", &self.base_url.as_ref().map(|_| "<redacted>"))`.
- `src/builder.rs`, doc comment on `BuildError::InvalidBaseUrl`: say that the string is a fixed reason and never contains the input.
- Rewrite the doc comments of `invalid_base_url_error_redacts_userinfo_credentials` and `invalid_base_url_error_does_not_panic_on_unparseable_input`, which describe `build()` calling `redact_endpoint` on raw input. Keep both tests.
- Search `src/` for other text that describes the old behaviour (`grep -n 'redact_endpoint\|InvalidBaseUrl' src/*.rs`) and correct it.

- [ ] **Step 5: Add the upgrade note to `CHANGELOG.md`**

Directly under `## [Unreleased]`:

```markdown
### Upgrade notes

- `BuildError::InvalidBaseUrl` now carries a fixed reason and no part of the rejected URL. Before, it carried the URL with the user name and password removed where that was possible. The `Debug` output of `LiteLlmModelBuilder` now shows a base URL as `<redacted>`.
```

- [ ] **Step 6: Run the tests and see them pass**

Run: `cargo test -p paigasus-helikon-providers-litellm --all-features`
Expected: all pass.

- [ ] **Step 7: Commit**

`fix(providers-litellm): SMA-544 keep the base url out of build errors and the builder debug output`

---

### Task 2: Shared secret-header constants

**Files:**

- Modify: `src/builder.rs` (`is_secret_header`, test `debug_output_redacts_every_secret_header_entry`)

**Interfaces:**

- Produces, private to `src/builder.rs`:

```rust
const SECRET_HEADER_EXACT: &[&str] = &[
    "authorization", "proxy-authorization", "api-key", "x-api-key", "x-litellm-api-key",
];
const SECRET_HEADER_PREFIXES: &[&str] = &["x-litellm-key"];
```

- [ ] **Step 1: Rewrite the test (it fails to compile until Step 3)**

`debug_output_redacts_every_secret_header_entry` keeps its loop body (build a model with the header, assert that the value is not in `{m:?}`). Its cases become: each name in `SECRET_HEADER_EXACT`, each of those in upper case, each entry of `SECRET_HEADER_PREFIXES`, each of those with `-alt` appended, and `X-LiteLLM-Key-Alt`.

Add a second test:

```rust
#[test]
fn required_secret_header_names_are_recognised() {
    // Hand-written on purpose: a name deleted from the constants must fail here.
    for name in [
        "authorization", "proxy-authorization", "api-key", "x-api-key",
        "x-litellm-api-key", "x-litellm-key", "x-litellm-key-alt",
    ] {
        assert!(is_secret_header(name), "`{name}` must be a secret header");
    }
    assert!(!is_secret_header("content-type"));
}
```

Update the doc comment of the first test to describe both tests.

- [ ] **Step 2: Run and see the compile failure**

Run: `cargo test -p paigasus-helikon-providers-litellm --all-features --lib secret_header`
Expected: `cannot find value SECRET_HEADER_EXACT`.

- [ ] **Step 3: Add the constants and make `is_secret_header` read them**

It lowercases the name, then checks `SECRET_HEADER_EXACT.contains` and `SECRET_HEADER_PREFIXES.iter().any(starts_with)`.

- [ ] **Step 4: Run and see the tests pass, then check both directions by hand**

Run: `cargo test -p paigasus-helikon-providers-litellm --all-features --lib secret_header`
Expected: pass. Then delete `"proxy-authorization"` from the constant, run again, see `required_secret_header_names_are_recognised` fail, and restore it.

- [ ] **Step 5: Commit**

`test(providers-litellm): SMA-544 share the secret header list between the predicate and its test`

---

### Task 3: Fixed auth input for tests that do not hold the lock

**Files:**

- Modify: `src/model.rs` (tests `capabilities_default_to_streaming_and_tools`, `caller_content_type_header_overrides_not_duplicates`)
- Modify: `tests/litellm_wire.rs` (eight `build()` calls, comment at `env_lock()`)
- Modify: `src/translate/mod.rs` (comment above `fn cfg()` in the test module)

- [ ] **Step 1: Add `.api_key("sk-test")` before `.build()` at each site**

In `tests/litellm_wire.rs` the sites are every `build()` call with no `.api_key(` in its builder chain, except the one in `no_authorization_header_when_no_key_is_configured`, which stays keyless. There are eight: in `base_url_already_ending_in_v1_does_not_double_the_segment`, `num_retries_is_sent_in_both_body_and_header`, `custom_headers_are_passed_through`, `non_sse_error_response_yields_a_single_classified_error`, `success_status_with_non_sse_content_type_yields_a_single_classified_error`, `unrelated_error_body_mentioning_context_window_is_not_misclassified`, `rate_limit_carries_retry_after` and the helper `captured_http_error`.

- [ ] **Step 2: Fix the comments**

- `tests/litellm_wire.rs`, doc comment on `ENV_LOCK`: add the rule that a test which does not hold this lock sets `.api_key(...)`, so that its input does not depend on a variable another test is changing.
- `src/translate/mod.rs`: rewrite the comment above `fn cfg()` to give that same reason. Remove the words "bare `getenv`, unsynchronized" and "genuine data race": `std::env::var` and `set_var` take the same lock inside the standard library.

- [ ] **Step 3: Check that no site was missed**

Run: `cargo test -p paigasus-helikon-providers-litellm --all-features`
Expected: all pass. Then read each `build()` call in `src/model.rs` tests and `tests/litellm_wire.rs` once more against the rule in Step 1.

- [ ] **Step 4: Commit**

`test(providers-litellm): SMA-544 give tests outside the env lock an explicit api key`
