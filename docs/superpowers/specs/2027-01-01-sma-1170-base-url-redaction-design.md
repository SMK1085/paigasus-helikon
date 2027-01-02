# SMA-1170 — keep the base URL out of provider errors and Debug output

Date: 2027-01-01. Ticket: SMA-1170. Crates:
`paigasus-helikon-providers-anthropic`, `paigasus-helikon-providers-gemini`,
`paigasus-helikon-providers-openai`, `paigasus-helikon-providers-litellm`.

## Intent

A user can put a credential in `base_url`: basic auth for a reverse proxy, a
gateway token in the path, or a key in the query string. The four providers
can print that credential in an error or in `Debug` output, and both go to
logs. SMA-544 closed the `InvalidBaseUrl` and builder `Debug` parts of this
leak in the LiteLLM provider. This change gives all four providers one
stricter rule: text that a provider makes never contains a caller-supplied
base URL, or any part of one.

## Goals

1. `BuildError::InvalidBaseUrl` from the four providers contains no part of
   the rejected input.
2. The `Debug` output of the four builders and the four built models
   contains no part of a caller-supplied base URL.
3. A `ModelError::Transport` that comes from a `reqwest::Error` contains no
   URL, and still names the kind of failure.
4. Each point has a test in each crate, and each crate's `CHANGELOG.md` has an
   upgrade note.

## Non-goals

- No change to which base URLs `build()` accepts or rejects. A base URL with a
  query string never worked in the Anthropic and Gemini providers (the request
  path is appended after the query), and a URL with no scheme such as
  `admin:pw@gw:4000` passes `Url::parse`. Both still build. A stricter
  validation is a behaviour change and needs its own ticket.
- No new public API, no new dependency, no hand-bumped version. The variant
  stays `InvalidBaseUrl(String)`, so release-plz makes a patch release.
- No protection for a credential in the default headers of a caller's own
  `reqwest::Client`. `reqwest::Client`'s `Debug` prints a header value unless
  the caller marked it sensitive. That is not the base URL.
- No change to error text that comes from a response body
  (`error.rs` mappings). That text is the server's, not the base URL.

## Anti-goals

- A cleverer redactor. Any design that still echoes part of a caller-supplied
  URL is a failure, even if it passes today's tests. SMA-544 rejected this for
  the reasons in its spec: URLs with no scheme, URLs that do not parse, and
  query strings all passed through a redactor that strips known shapes.

## Current behaviour

| Place | Anthropic | Gemini | OpenAI |
| -- | -- | -- | -- |
| `InvalidBaseUrl` | raw input | raw input | input with the userinfo replaced by `<redacted>`; path and query stay |
| Builder `Debug` | derived, prints `base_url` raw | hand-written, prints `base_url` raw | `BaseUrl` wrapper, userinfo replaced; path and query stay |
| Model `Debug` | derived over `Config`, prints `base_url` raw | derived over `Config`, prints `base_url` raw | hand-written, userinfo replaced; path and query stay |
| `Transport` from a send error | reqwest text, ends with `for url (…)` | same | `without_url()` and then the URL with the userinfo replaced |
| `Transport` from a body read error | reqwest decode error, which has no URL today | same | its own `transport_error` appends the URL with the userinfo replaced |

Two facts about the reqwest text (reqwest 0.13, `src/error.rs` and
`extract_authority`):

- reqwest removes the userinfo only from a URL with an authority. The path
  and the query always stay.
- `admin:s3cret@gw:4000` parses as a URL with scheme `admin`, so `build()`
  accepts it in all three providers. The first request then fails with a
  builder error whose text holds the full string, password included. In the
  Anthropic and Gemini providers that text becomes the `Transport` error
  unchanged.
- `Response::bytes_stream()` maps a body error with `error::decode`, which
  sets no URL. So a body read error has no `for url (…)` part unless the
  provider adds one, and only the OpenAI provider does.

The OpenAI model also takes its base URL from the `OPENAI_BASE_URL`
environment variable (`async_openai::config::OpenAIConfig::new`), so its
model `Debug` can hold a caller-supplied URL when the builder's `base_url`
was never called.

The LiteLLM provider has two places left after SMA-544. The send error in
`src/model.rs` uses the reqwest text with `for url (…)`. `Config`'s `Debug`
prints the endpoint through `redact_endpoint`, with the userinfo removed and
the host and the path kept.

## Approaches

1. **Fixed text, no part of the input (chosen).** `InvalidBaseUrl` carries a
   reason that does not depend on the input text. `Debug` prints `<redacted>`
   for any caller-supplied base URL. `Transport` errors drop the URL with
   `reqwest::Error::without_url()` and add a fixed category text. It cannot
   leak, and it follows the rule of SMA-544 for `InvalidBaseUrl` and the
   builder. The cost: a log no longer names the proxy host or the request
   URL. Without the URL, reqwest's text is only a kind such as
   `error sending request` or `builder error`, so the category text (design
   section 3) carries the diagnosis.
2. **Print scheme and host only.** Keeps the host for diagnosis. Rejected: it
   needs a parse, so it has a fallback branch for input that does not parse,
   and a token can also be in a host label. It is the "cleverer redactor" of
   the anti-goal.
3. **Keep OpenAI's userinfo redaction and extend it to the query.** Rejected
   for the same reason, and a token in the path still shows.

Sven chose approach 1, and chose to include the OpenAI provider and the two
remaining LiteLLM places in this PR.

## Design

The same three rules apply in each crate. Each crate keeps its own small
helper; there is no shared crate for them, because the providers share
no internal dependency besides `core` and a `core` API would force a `core`
bump (see `CLAUDE.md`, version caveats).

### 1. `InvalidBaseUrl`

`build()` fails only when `Url::parse` fails, so the reason is the
`url::ParseError` rendered with `Display`, for example
`invalid base URL: invalid port number`. `url::ParseError` is an enum with no
payload: it derives `Copy` and has no lifetime parameter, so it can neither
own nor borrow input, and each `Display` text is a literal. (My call: this
keeps some diagnostic value now that the URL itself is gone.)

Each crate keeps its current `#[error]` prefix: `invalid base URL:` in
Anthropic and OpenAI, `base_url is not a valid URL:` in Gemini. The doc comment of each variant
says that the text holds no part of the URL.

### 2. `Debug`

- **Builders.** `base_url: None` prints as `None`. `Some(_)` prints as
  `Some("<redacted>")`. Anthropic: replace the derive with a hand-written
  impl, or wrap the field in a private newtype whose `Debug` prints
  `<redacted>` (builder's choice; OpenAI already has such a `BaseUrl`
  newtype). All other fields print as they do today.
- **Models.** A caller-supplied base URL prints as `<redacted>`. The
  built-in default still prints, so the common case stays readable:
  - Anthropic `Config.base_url` is a `String` that holds the default when the
    caller set none. Print it only when it equals `DEFAULT_BASE_URL` byte for
    byte; otherwise print `<redacted>`.
  - Gemini `Config.base_url` is an `Option`. `None` prints as `None`;
    `Some(_)` prints as `Some("<redacted>")`.
  - OpenAI: print `config.api_base()` only when it equals
    `async_openai::config::OPENAI_API_BASE` byte for byte; otherwise the
    `config` field shows `<redacted>` as its base. This also covers
    `OPENAI_BASE_URL`.
  - LiteLLM has no default endpoint, so `Config`'s `Debug` always prints
    `endpoint` as `<redacted>`. `redact_endpoint` has no caller after this
    change. Delete it and its test. The test
    `debug_output_redacts_endpoint_userinfo_and_extra_body_values` changes
    its "a valid endpoint must stay readable" assertion to the new rule. The
    builder's `Debug` and `InvalidBaseUrl` are already correct (SMA-544).
- `redact_userinfo` and the text-based logic of `BaseUrl` in the OpenAI
  provider have no caller after this change. Delete them and their tests.

### 3. `Transport`

Each crate gets one private helper that turns a `reqwest::Error` into a
`ModelError::Transport`. Its text is `e.without_url()` rendered with
`Display`, followed by one fixed category text that the helper picks from the
error's kind. No input byte reaches the text. The pattern is `sanitize_err`
in `crates/paigasus-helikon-tools/src/web/backends/mod.rs`.

| Check | Category text |
| -- | -- |
| `is_builder()` | `the request could not be built; if base_url is set, check that it starts with http:// or https://` |
| `is_timeout()` | `timeout` |
| `is_connect()` | `connection error` |
| none of these | no category text |

The first row matters most: `base_url("localhost:4000")` passes `build()`
(its scheme parses as `localhost`) and then fails on the first request as a
builder error. The URL in the text showed the cause before; the category text
shows it now. The exact wording is the builder's; the four crates use the
same wording.

Call sites:

- Anthropic: the send error in `post_once` (`src/model.rs`).
- Gemini: the send error in the stream (`src/model.rs`).
- OpenAI: `transport_error` in `src/backend/transport.rs` becomes this helper
  and stops taking the URL.
- LiteLLM: the send error in the stream (`src/model.rs`).

Body read errors in Anthropic, Gemini and LiteLLM hold no URL today (see "Current
behaviour"). As defence in depth against a later reqwest change, strip the
URL where the stream is created in `model.rs`:
`response.bytes_stream().map_err(reqwest::Error::without_url)`. Do not edit
`sse_body.rs`: it must stay byte-identical in four crates
(`the_copies_are_the_same` in
`tests/provider-stream-conformance/tests/byte_order_mark.rs`). The code that
reads the error kind for the "cut after a complete turn" rule keeps working,
because `without_url()` does not change the kind.

## Tests

Each crate gets these tests. Each URL carries a marker in every part that can
hold a credential, and in the host: for example
`http://SECRET-user:SECRET-pw@secret-host.example:4000/SECRET-path?key=SECRET-q`.
Each test asserts that the output holds no `secret` marker, compared without
case (URL parsing makes the host lowercase). The host has a marker of its own
because two `ParseError` texts contain the word `host`.

1. **`InvalidBaseUrl`.** Inputs that do not parse, with a marker in the
   userinfo, the host, the path and the query (for example the URL above with
   port `notaport`). Assert on both `Display` and `Debug` of the error.
2. **Builder `Debug`.** A valid URL with all markers. Assert `<redacted>` is
   present.
3. **Model `Debug`.** The same URL, built. Assert `<redacted>` is present.
   A second case asserts that the default endpoint still prints (Anthropic,
   OpenAI) or that `base_url` is `None` (Gemini). The OpenAI default case
   sets `.base_url(OPENAI_API_BASE)` explicitly, so that an exported
   `OPENAI_BASE_URL` cannot change it.
4. **OpenAI model `Debug` with a base URL from the config.** Build through
   the crate-internal `OpenAiModel::new` with
   `OpenAIConfig::new().with_api_base(<marker URL>)`. This covers the
   `OPENAI_BASE_URL` path with no environment change.
5. **`Transport` from a send error, two cases.**
   - A URL with no http scheme, `user:SECRET@secret-host.example:4000/v1`.
     Assert the error is `Transport`, holds no marker, and holds the
     category text of a builder error.
   - `http://127.0.0.1:1/SECRET-path`, where nothing listens, so that the
     connection is refused. (Not a port that was bound and then dropped: a
     parallel test's server can reuse a freed port.) Assert the error is
     `Transport` and holds no marker and no `for url`.
   The OpenAI provider has the first case already; its assertions change.
6. **The helper.** A unit test builds a `reqwest::Error` that has a URL (for
   example from a failed send) and asserts that the helper's text holds no
   `for url`. No test for the body read strip in Anthropic and Gemini: the
   assertion would pass before the change and prove nothing.

LiteLLM gets tests 3 (no default case), 5 and 6 only; SMA-544 added 1 and 2.

Existing OpenAI tests that assert `<redacted>@host` or `localhost:4000/v1`
in the output change to the new rule.

## Documentation

- `CHANGELOG.md` of Anthropic, Gemini and OpenAI: an `### Upgrade notes` entry
  under `## [Unreleased]`, in the wording style of the LiteLLM note. Each
  note states four points: `InvalidBaseUrl` now carries a reason and no part
  of the URL; the builder's `Debug` shows a base URL as `<redacted>`; the
  model's `Debug` shows a base URL other than the default as `<redacted>`;
  a `Transport` error from a failed request holds no URL. OpenAI's note says
  that it replaces the base-URL note of 0.6.13.
- Anthropic: one sentence on the base URL next to the existing `Debug`
  sentence in `README.md` and in the `lib.rs` crate doc.
- OpenAI: one sentence in `README.md` where it describes `base_url`.
- LiteLLM: extend the existing `[Unreleased]` upgrade note with the model
  `Debug` and `Transport` points. No README edit.
- Gemini: no README edit; it has no `base_url` or `Debug` section.
- mdBook: the same sentence in the OpenAI `base_url` bullet of
  `docs/book/src/concepts/model-providers.md`, which mirrors the README.

## Release

No version is hand-bumped. The four crates get a patch bump from release-plz.
The commits use `fix(providers-…)` per crate, or one `fix(providers)` commit.

## Left to the builder

- Newtype or hand-written `Debug` in each crate.
- The exact place where the body read error loses its URL.
- The exact wording of the CHANGELOG and README sentences.
