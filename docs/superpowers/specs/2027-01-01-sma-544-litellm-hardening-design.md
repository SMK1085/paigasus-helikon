# SMA-544 — LiteLLM provider hardening

Date: 2027-01-01. Ticket: SMA-544. Crate: `paigasus-helikon-providers-litellm`.

## Intent

Close three small residuals that PR #199 (SMA-451) parked. One of them leaks a
credential into an error message. The other two are test hygiene.

## Goals

1. `BuildError::InvalidBaseUrl` never contains any part of the rejected input,
   and the builder's `Debug` output never contains the base URL.
2. No test reads the `LITELLM_*` auth variables while another test in the same
   binary can change them, unless it holds that binary's `env_lock()`.
3. The secret-header redaction test reads the same list as `is_secret_header`,
   and still fails when a required name is deleted from that list.

## Non-goals

- No change to which base URLs are accepted or rejected.
- No change to `Config`'s `Debug` output for a valid endpoint.
- No new public API, no new dependency, no hand-bumped version.
- No injectable environment source for the builder (see "Approaches", item 2).
- No change to the other providers. The Anthropic and Gemini providers put the
  raw base URL in their own `InvalidBaseUrl`, and the OpenAI provider redacts
  only the userinfo. Those need their own ticket.
- No change to test binaries that never change the environment
  (`tests/cancellation.rs`, `tests/cut_body_wire.rs`, `tests/streaming.rs`,
  `tests/live.rs`).

## Anti-goals

- A cleverer redactor. Any design that still echoes part of an unvalidated
  input is a failure, even if it passes today's tests.

## Current behaviour

### 1. `InvalidBaseUrl` echoes the input

`build()` maps a `normalise_endpoint` failure to
`BuildError::InvalidBaseUrl(redact_endpoint(&base))` (`src/builder.rs`).
`redact_endpoint` parses the input and blanks the userinfo. It leaks in at
least these cases:

| Input | Why it leaks |
| -- | -- |
| `admin:s3cret@gw:4000` | Parses as a cannot-be-a-base URL with scheme `admin`. `set_username` and `set_password` return `Err(())`, the results are dropped, and the string comes back unchanged. This is the case in the ticket. |
| `http://admin:s3cret@gw:notaport` | Does not parse, so the fallback branch returns the raw string. The doc comment says such a string "has no credential to leak". That is false. |
| `http://gw:4000/x?api_key=sk-live` | Parses, has no userinfo, and is returned with its query intact. The query is the reason for the rejection. |

The ticket names only the first case. The second and third were found while
reading the code for this spec. They are examples, not a full list:
`sk-live@gw` and `http://gw/x#token` leak in the same way.

The builder has a second leak that needs no bad input.
`LiteLlmModelBuilder`'s `Debug` prints `base_url` as given, so
`format!("{builder:?}")` on `http://admin:s3cret@gw:4000`, a supported
deployment shape, prints the password. The spec review found this. It is not
in the ticket.

### 2. Tests that read the auth environment

`build()` reads `LITELLM_API_KEY` and `LITELLM_PROXY_API_KEY` only when no key
was set on the builder. Two test binaries also change those variables:

- The library unit tests. `src/builder.rs` tests change them under `env_lock()`.
  `src/model.rs` has two `build()` calls with no `.api_key()`
  (`capabilities_default_to_streaming_and_tools`,
  `caller_content_type_header_overrides_not_duplicates`).
  `src/translate/mod.rs` already sets a key at each site.
- `tests/litellm_wire.rs`. `no_authorization_header_when_no_key_is_configured`
  removes and restores the variables under its own lock. Eight other `build()`
  calls in the file set no key. The ticket counted two; the file has grown.

The other integration test binaries do not change the environment, so they are
out of scope.

The ticket calls this a `getenv`/`setenv` data race. That is too strong:
`std::env::var`, `set_var` and `remove_var` take the same lock inside the
standard library, so these Rust-only accesses are not undefined behaviour.
What is left is that these tests read a value another test in the same binary
is changing. No test asserts on it today. The change is still worth one line
per site, because the tests then have a fixed input.

The comment in `src/translate/mod.rs` (above its first `build()` call) makes
the same "genuine data race" claim.

### 3. Hand-copied header table

`is_secret_header` is a chain of `==` comparisons and one `starts_with`. The
test `debug_output_redacts_every_secret_header_entry` has its own list. A name
added to the predicate and not to the test is not covered.

## Approaches

### Item 1

- **A. Carry a fixed reason, not the input (chosen).** The ticket recommends
  it. It closes all three leaks and every future one, because no input bytes
  reach the error.
- B. Extend the redactor (return a placeholder when the URL cannot be changed,
  strip the query, handle parse failures). Rejected: it is a list of known
  shapes, and the cases above show that such a list is incomplete. The OpenAI
  provider's `redact_userinfo` is this approach, and it keeps the query. The
  two providers' errors will differ after this change. That is deliberate.
- C. Make the variant a unit variant or give it a typed reason. Rejected: it
  changes a public type, which needs a breaking bump of the crate and of the
  facade, for no gain over A.

### Item 2

- **A. Set `.api_key("sk-test")` at each site (chosen).** The ticket asks for
  it, and `src/translate/mod.rs` already does it.
- B. Give the builder an injectable environment lookup so that no unit test
  changes the process environment. Rejected for this ticket: it is a larger
  refactor of the builder tests, and `tests/litellm_wire.rs` uses only the public API,
  so it could not use a private seam.

### Item 3

One sensible way: shared constants, as the ticket says.

## Design

### Item 1

`transport::UrlError` becomes an enum with one variant per rejection:

| Variant | When | Reason text |
| -- | -- | -- |
| `Unparseable` | `Url::parse` fails, or the path cannot be edited | `not a valid URL` |
| `UnsupportedScheme` | scheme is not `http` or `https` | `it must start with http:// or https://` |
| `QueryOrFragment` | a query or fragment is present | `a query string or fragment is not allowed` |

`UrlError` gets a `reason(&self) -> &'static str` method. The `&'static str`
return type is what keeps input bytes out of the error. `build()` stores
`err.reason().to_owned()` in `InvalidBaseUrl`. The variant type stays
`InvalidBaseUrl(String)` and the `Display` prefix stays `invalid base URL:`.
The message for `localhost:4000` becomes
`invalid base URL: it must start with http:// or https://`.

The path-edit failure inside `normalise_endpoint` maps to `Unparseable`. It
cannot be reached after the scheme check, so it gets no test.

Accepted cost: the error no longer shows the value, and it does not say
whether the value came from `.base_url()`, `LITELLM_API_BASE` or
`LITELLM_PROXY_API_BASE`.

`LiteLlmModelBuilder`'s `Debug` prints `base_url` as `Some("<redacted>")` or
`None`. It does not pass the raw value to `redact_endpoint`, which would keep
a query string.

The doc comment on the variant changes to say that the string is a fixed
reason and never contains the input.

`redact_endpoint` now has one caller, `Config`'s `Debug`, which passes an
already normalised endpoint. It fails closed: if the string does not parse, or
if either setter fails, it returns `<redacted>`. Its doc comment is cut to
match.

### Item 2

Add `.api_key("sk-test")` to the two sites in `src/model.rs` and the eight
sites in `tests/litellm_wire.rs`. Leave
`no_authorization_header_when_no_key_is_configured` as it is. The tests in
`src/builder.rs` hold `env_lock()` and stay as they are.

Add a short comment next to `env_lock()` in `tests/litellm_wire.rs` that
states the rule: a test that does not hold the lock sets a key, so that its
input is fixed. Rewrite the comment in `src/translate/mod.rs` to give the same
reason and drop the data-race claim.

### Item 3

In `src/builder.rs`:

```rust
const SECRET_HEADER_EXACT: &[&str] = &[
    "authorization", "proxy-authorization", "api-key", "x-api-key", "x-litellm-api-key",
];
const SECRET_HEADER_PREFIXES: &[&str] = &["x-litellm-key"];
```

`is_secret_header` lowercases the name and checks both constants. The test
has two parts:

- Cases built from both constants: each exact name, each exact name in upper
  case, each prefix, and each prefix with a suffix. This covers a name that is
  added later.
- A hand-written list of required names, each asserted with
  `is_secret_header`: the five exact names, `x-litellm-key` and
  `x-litellm-key-alt`. This catches a deleted name, which the first part
  cannot, because a deleted name also deletes its case.

The test's doc comment is updated to describe both parts.

## Tests

Written before the change they cover.

- `build()` with each of the three inputs in the table above: the full
  `to_string()` equals the expected fixed message, and `{err:?}` contains none
  of `admin`, `s3cret`, `gw`, `sk-live`.
- One test per reachable `UrlError` variant asserts the reason text.
- `redact_endpoint("not a url")` and `redact_endpoint("admin:s3cret@gw:4000")`
  both return `<redacted>`. The second is the setter-failure branch.
- `format!("{builder:?}")` for a builder with
  `http://admin:s3cret@gw:4000/x?k=sk-live` contains none of `admin`,
  `s3cret`, `gw`, `sk-live`.
- The existing `invalid_base_url_*` tests are kept. Their doc comments, which
  describe `build()` calling `redact_endpoint` on raw input, are rewritten.
- The header test as described in item 3. To check it by hand, add a name to
  `SECRET_HEADER_EXACT` and see that the test covers it with no test edit,
  then delete a required name and see that the test fails.

## Release and documentation

- Commit type `fix(providers-litellm)`. release-plz gives the crate a patch
  bump. No core API is used, so no other crate changes.
- The error text and the builder's `Debug` output are the only user-visible
  changes. The crate README, the facade README and the mdBook do not quote
  either, so they need no edit.
- Add an upgrade note under `## [Unreleased]` in the crate's `CHANGELOG.md`,
  as the OpenAI provider did in 0.6.13: `BuildError::InvalidBaseUrl` now
  carries a fixed reason and not the URL, and the builder's `Debug` output
  shows the base URL as `<redacted>`.

## Left to the implementer

- The exact wording of the comments in `tests/litellm_wire.rs` and
  `src/translate/mod.rs`.
