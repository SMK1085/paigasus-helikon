# SMA-848 — Anthropic: no forced `tool_choice` where the API rejects it

- **Linear:** [SMA-848](https://linear.app/smaschek/issue/SMA-848/anthropic-provider-sends-a-forced-tool-choice-to-claude-sonnet-55-and)
- **Crate:** `paigasus-helikon-providers-anthropic`
- **Date:** 2026-12-10
- **Reference design:** `docs/superpowers/specs/2026-11-21-sma-839-bedrock-native-structured-output-design.md`
  (SMA-839), and the shipped Bedrock code (`policy.rs`, `fallback.rs`, `translate/native.rs`,
  `translate/native_schema.rs`), which also has the SMA-846 thinking rule.
- **Probes:** `docs/superpowers/probes/2026-12-10-sma-848-anthropic-native-output-probe.py` and
  `docs/superpowers/probes/2026-12-10-sma-848-anthropic-thinking-probe.py`
- **Status:** approved by Sven on 2026-12-10 (section 11 calls 1 to 4 stand as written)

## 1. Intent

The direct Anthropic provider sends a forced `tool_choice` in two cases:

- `ResponseFormat::JsonSchema` and `JsonObject`. The provider synthesizes a hidden tool and sends
  `tool_choice: {"type":"tool"}` (`src/translate/response_format.rs`).
- `ToolChoice::Required` (`{"type":"any"}`) and `ToolChoice::Tool` (`{"type":"tool"}`)
  (`src/translate/mod.rs`, `translate_tool_choice`).

The API rejects a forced choice in two situations (section 2):

1. **The model rejects it.** Claude Sonnet 5.5, Opus 5.5 and Fable 5.2 return HTTP 400
   `tool_choice: type "tool" and "any" are not supported for this model.`
2. **Manual thinking is on.** With `ExtendedThinking::Enabled { budget_tokens }`, the API returns
   HTTP 400 `Thinking may not be enabled when tool_choice forces tool use.` `Adaptive` thinking does
   not cause this rejection.

In both situations, structured output and `Required` / `Tool` fail with `ModelError::Rejected`.
`KNOWN_MODELS` reports `structured_output: true` for these models (PR #403). Sven decided on
2026-11-28 to keep that value until this check had a result.

This change makes structured output work in both situations through the Anthropic **native
structured output** (`output_config.format`). It also stops the provider from sending a forced
`tool_choice` in them. The design copies the SMA-839 Bedrock design (a static rule, a runtime
fallback, and native output) and changes it where the direct API behaves differently.

## 2. Evidence (live probes)

### 2.1 SMA-879 probe, 2026-12-05 (Sven)

Streaming `POST /v1/messages`, `anthropic-version: 2023-06-01`, one tool per request.
`claude-sonnet-5-5` and `claude-opus-5-5` returned HTTP 400 `invalid_request_error` for
`tool_choice` `tool` and `any`, in 12 of 12 calls for each model. `claude-haiku-5-5`,
`claude-sonnet-4-6` and `claude-haiku-4-5` accepted both values.

### 2.2 SMA-848 probe 1, 2026-12-10

Script: `2026-12-10-sma-848-anthropic-native-output-probe.py`. Direct `POST /v1/messages`,
`anthropic-version: 2023-06-01`, no beta header, no thinking unless the row says so. Prompt:
`Give a transaction: deposit of 100 USD.` Schema: an object with `kind` (enum), `amount` (number),
`currency` (string), all required, `additionalProperties: false`.

| Request | Model | Result | Request ID |
| --- | --- | --- | --- |
| `tool_choice: any` | Sonnet 5.5 | 400 `invalid_request_error`: `tool_choice: type "tool" and "any" are not supported for this model.` | `req_011ChtJCwBsZF8pVoyUaMeNc` |
| `tool_choice: tool` | Sonnet 5.5 | 400, same text | `req_011ChtJCzejM7eXpM2i9aP8G` |
| `tool_choice: any` | Opus 5.5 | 400, same text | `req_011ChtJD3sxRgdJxS27Kz6As` |
| `tool_choice: tool` | Opus 5.5 | 400, same text | `req_011ChtJD7Ct7GUy2X6VhXMMs` |
| `tool_choice: any` / `tool` | Haiku 5.5, Sonnet 5 | 200, `tool_use` | `req_011ChtJDAWZTYdwYmNNbfAcR`, `req_011ChtJDMDVajGfJENxJxEDQ` |
| `output_config.format` (`json_schema`), streaming and not | Sonnet 5.5, Opus 5.5, Haiku 5.5, Sonnet 5 | 200, one `text` block, `text_delta` only, valid JSON, `end_turn` | `req_011ChtJDk5RCVuxVwkyqDU3J` (Sonnet 5.5), `req_011ChtJE3UB7s4uNyqtRjccZ` (Opus 5.5) |
| `output_config` = `format` + `effort: low` | Sonnet 5.5, Opus 5.5 | 200, valid JSON | `req_011ChtJEmp86Wgft3E33Wwzs` |
| `output_config.format` + a user tool, `tool_choice: auto` or omitted | Sonnet 5.5, Opus 5.5 | 200, valid JSON | `req_011ChtJFP2wQAVnupPWjMDjV` |
| `output_config.format` + a user tool + `tool_choice: none` | Sonnet 5.5, Opus 5.5 | 200, valid JSON | `req_011ChtJHNUFxFWojhtJqrKMp` |
| `output_config.format`, history with `tool_use` / `tool_result`, **no `tools`** | Sonnet 5.5, Opus 5.5 | 200, valid JSON | `req_011ChtJGP2Dta3zY721C3uXa` |
| Same, plus the synthesized tool as an anchor, no `tool_choice` | Sonnet 5.5 | 200, **the model called the anchor** (`tool_use`), no text | `req_011ChtJGXZg7Z6qS4LKx6NBS` |
| Same, plus the synthesized tool as an anchor, no `tool_choice` | Opus 5.5 | 200, valid JSON as text | `req_011ChtJH5ATMHt7x7kjFJFCB` |

**Difference from Bedrock.** Bedrock requires a `toolConfig` when the history has `toolUse` /
`toolResult`, so SMA-839 added an anchor tool. The direct API accepts the history with no `tools`.
An anchor is not necessary, and it is harmful: Sonnet 5.5 called it instead of answering with text.

### 2.3 SMA-848 probe 2, 2026-12-10

Script: `2026-12-10-sma-848-anthropic-thinking-probe.py`. Streaming. "The crate's `Adaptive` body"
is `thinking: {"type":"adaptive","block_binding":{"prefix_mismatch_behavior":"drop_block"}}` with
the beta header `thinking-binding-controls-2026-08-01`, as `build_body` and `http.rs` send it.

| Request | Model | Result | Request ID |
| --- | --- | --- | --- |
| `tool_choice: any` / `tool` + the crate's `Adaptive` body | Haiku 5.5, Sonnet 5, Sonnet 4.6 | 200, `tool_use` (accepted) | `req_011ChtLbYffVzUkygKqHyYwu`, `req_011ChtLbkhxewigGjBwk3vbG`, `req_011ChtLbxpUNKN1qD2YJrmMh` |
| `tool_choice: any` + `thinking: enabled, budget_tokens: 1024` | Haiku 4.5 | 400 `invalid_request_error`: `Thinking may not be enabled when tool_choice forces tool use.` | `req_011ChtLc9qkn8j9eVxfQT24P` |
| `tool_choice: tool` + `thinking: enabled` | Haiku 4.5 | 400, same text | `req_011ChtLcDt6HbQp9hmx8CuML` |
| `output_config` = `format` + `effort: max`, the crate's `Adaptive` body | Sonnet 5.5, Opus 5.5, Haiku 5.5, Sonnet 4.6 | 200, `thinking` + `text` blocks, valid JSON | `req_011ChtLcHCGXjSX4oYkbaYJ5`, `req_011ChtLcTDHEvKFa1nTGYhjb`, `req_011ChtLccNgzZGVsLAU7R2MP`, `req_011ChtLctmfgPndbvx9AFtRs` |
| Same | Sonnet 5 | 200, `text` only (no thinking), valid JSON | `req_011ChtLckZ4pMM4os8mZEFoW` |
| `output_config.format` + `thinking: enabled` | Haiku 4.5 | 200, `thinking` + `text`, valid JSON | `req_011ChtLdbtwT1hsZR6MLWZQL` |
| `tool_choice: any` / `tool`, no thinking | Opus 5 | 200, `tool_use` (accepted) | `req_011ChtLdsrdnwXi7QyJZk55A` |
| `tool_choice: any` | **Fable 5.2** | 400: `tool_choice: type "tool" and "any" are not supported for this model.` | `req_011ChtLe9dAeuNPcKB7mZgqV` |
| `tool_choice: tool` | Fable 5.2 | 400, same text | `req_011ChtLeD8kRuVbjnJBSWn4r` |
| `output_config.format` + `tool_choice: auto` / `none`, **no `tools` key** | Sonnet 5.5 | 200, valid JSON | `req_011ChtLeGTRkv1pzgiL9K83v`, `req_011ChtLeQbKsc7Xw9AipWPVX` |

`claude-fable-5` and `claude-fable-5-1` were not probed.

**Difference from Bedrock.** On Bedrock, SMA-846 found that any thinking mode makes the API reject a
forced choice. On the direct API, only `Enabled` does. `Adaptive` with a forced choice is accepted.

### 2.4 Native output schema support (Sonnet 5.5)

Each row sent one keyword in an otherwise valid schema (probe 1 group 8, probe 2 group E). A
rejection is HTTP 400 `invalid_request_error` with a message that starts with
`output_config.format.schema:`.

| Accepted | Rejected |
| --- | --- |
| `$ref` with `$defs` or `definitions`, `anyOf` (also `anyOf` with `null` for an optional struct), `allOf`, `enum`, `const`, `format` (`date`, `uint32`, `uint8`, `int64`, `double`), `pattern`, `minLength`, `maxLength`, `minItems` 1, `type: ["number","null"]`, `type: ["object","null"]`, `$schema`, `title`, `description`, `default`, `examples`, `deprecated`, `readOnly`, `writeOnly`, optional properties, `if` / `then` / `else` | `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `multipleOf`, `minItems` 2, `maxItems`, `uniqueItems`, `prefixItems`, `not`, `oneOf` (`Schema type 'oneOf' is not supported`), an object without `additionalProperties` (also nested, also `{"type":"object"}` alone), `additionalProperties: true`, `additionalProperties` as a schema (a map), `patternProperties`, `propertyNames`, a recursive `$ref` (`Circular reference detected`), the empty schema `{}` |

The probed limits are the same as on Bedrock (SMA-839 section 2.2), except that the direct API
accepts `if` / `then` / `else`. The design does not use that difference (section 7.6).

## 3. Goals

1. A request is never sent with a forced `tool_choice` when the handle is known to get a rejection:
   a model of the static rule, a handle with `ExtendedThinking::Enabled`, or a handle that learned
   the rejection.
2. `ResponseFormat::JsonSchema` on these handles returns JSON that agrees with the **rewritten**
   schema (section 7.6), through native output. This includes the core finalizing turn after a tool
   round (`tools: Vec::new()` with the full conversation).
3. A future Claude model that also rejects a forced `tool_choice` works without a code change. It
   costs at least one rejected request for each model handle (section 7.4, concurrency).
4. `capabilities()` tells the truth. `structured_output: true` stays correct, because the native
   path supplies it.
5. The crate README, the crate docs and the mdBook are correct.

## 4. Non-goals

- Native output for the other Claude models with thinking `Disabled` or `Adaptive`. They keep the
  forced-tool path, which works today.
- A public API to select the path. The builder gets no new method.
- A shared crate for the schema rewrite. The function is copied (section 7.6).
- Changes to the Bedrock provider.

## 5. Anti-goals

- A forced `tool_choice` must not go to a handle of goal 1, also not on the first request.
- The fallback must not hide other errors. Only the exact rejection (section 7.4) starts it. It
  occurs at most one time for each request.
- The fix must not change the request for handles that work today: every model that is not in the
  static rule, with thinking `Disabled` or `Adaptive`, on a handle that did not learn. Their
  request bodies stay byte-identical, and the existing snapshot files stay unchanged.
- No anchor tool on the native path (section 2.2).

## 6. Approaches

Sven picked approach A on 2026-12-10.

| | Approach | Trade-off |
| --- | --- | --- |
| **A** | **Copy the SMA-839 design: a static rule, a runtime fallback, and native output.** | **Chosen.** Structured output works on the affected handles. Other handles do not change. A future model with the same limit recovers without a release. It is the largest of the three and needed new probes (section 2). |
| B | A static rule only. Set `structured_output: false` for the affected models and omit `Required` / `Tool`. | Small, no probe. The newest models lose structured output, and a future model fails again with a 400. |
| C | Native output for every Claude model. | One path, but it changes the request for handles that work today and needs probes on every model. SMA-839 made this an anti-goal. |

## 7. Design

### 7.1 The output path

Add a crate-private enum, as in the Bedrock `policy.rs`:

```rust
pub(crate) enum OutputPath {
    /// Today's behavior: JsonSchema/JsonObject → forced synthesized tool.
    ForcedTool,
    /// Native structured output; no forced tool_choice of any kind.
    Native,
}
```

`build_body` gets the path as an input. On `ForcedTool`, the function produces exactly the body of
today.

### 7.2 The forced-choice policy

One crate-private type holds the rules and the per-handle log state, as in the Bedrock
`policy.rs`:

```rust
pub(crate) struct ForcedChoicePolicy {
    rejects_static: bool,      // rule A, fixed at build()
    manual_thinking: bool,     // ExtendedThinking::Enabled, fixed at build()
    learned: AtomicBool,       // rule B, set at runtime
    warned: [AtomicBool; 3],   // one flag for each NativeNotice kind
}
impl ForcedChoicePolicy {
    fn path(&self) -> OutputPath;       // Native if manual_thinking || rejects_static || learned
    fn record_rejection(&self) -> bool; // swap(true); true only the first time
    fn note(&self, n: NativeNotice, model_id: &str); // warn! once for each handle and kind
}
```

- `manual_thinking` is `true` only for `ExtendedThinking::Enabled { .. }`. `Adaptive`, `Disabled`,
  effort and beta headers do not change the path (section 2.3). This is narrower than the Bedrock
  rule, which takes every thinking mode.
- `NativeNotice` has three kinds: `RequiredOmitted`, `ToolOmitted`, `JsonObjectAsText`. With
  `manual_thinking`, the texts of `RequiredOmitted` and `ToolOmitted` name thinking as the cause;
  otherwise they say that the model rejects a forced choice (as in the Bedrock `notice_text`).
- `AnthropicModel` holds `policy: Arc<ForcedChoicePolicy>` next to `cfg`. The stream that `invoke`
  returns is `'static`, so it holds a clone of the `Arc`. Do not put the atomics into `Config`.
- A new `AnthropicModel` starts with `learned = false`. The policy is per handle, as in SMA-839.
  A test-only constructor turns rule A off.

### 7.3 Rule A — the static model rule

Add `pub(crate) fn rejects_forced_tool_choice(model_id: &str) -> bool`. It returns `true` when the
lowercased model ID contains `claude-sonnet-5-5`, `claude-opus-5-5` or `claude-fable-5-2`. A
`contains` match (not `starts_with` or equality) also covers dated IDs and gateway forms reached
through `base_url`, for example `claude-sonnet-5-5-20261101`, `us.anthropic.claude-sonnet-5-5`,
`anthropic/claude-opus-5-5` and `claude-fable-5-2@20261101`.

The match must not hit `claude-sonnet-5`, `claude-opus-5`, `claude-haiku-5-5`, `claude-fable-5` or
`claude-fable-5-1`. The first three accept a forced choice (section 2). The two Fable models were
not probed; rule B covers them.

### 7.4 Rule B — the runtime fallback

**Classifier.** A pure function, for example
`fn is_forced_choice_rejection(status: u16, error_type: &str, message: &str) -> bool`. It returns
`true` only when the status is 400, the error type is `invalid_request_error`, and the message
contains `type "tool" and "any" are not supported`. The thinking text (`Thinking may not be enabled
when tool_choice forces tool use.`) does **not** match: the static thinking input covers that case,
and the handle cannot learn it, because it depends on the handle's configuration, not on the model.

**Bodies.** `invoke` builds the first body with `policy.path()`. If that body has a `tool_choice`
of type `any` or `tool`, `invoke` also builds the native body at once
(`build_body(cfg, req, OutputPath::Native)`) and keeps it as a `Result`. Thus:

- Every build error of the first body returns from `invoke` before the stream starts, as today.
- A build error of the native body does not fail the first request. It is yielded only if the
  fallback needs that body.
- The stream owns two built bodies, not the `ModelRequest` or the `Config`. The cost is one more
  body build for each forced request on a handle that never learns.

**Flow, inside the stream.**

1. Send the first body. The rejection arrives as the HTTP 400 response of the initial call. It does
   not arrive as an in-stream event (section 2.1).
2. On a non-success status, read the error body one time. Parse `error.type` and `error.message`.
   Both the classifier and `map_error_type` use the parsed values.
3. Start the fallback only if all of these are true: a native body was built (that is, the first
   body had a forced choice), the classifier returns `true`, and this request has not done a
   fallback already.
4. The fallback: call `record_rejection()`. If it returns `true`, log one `warn!` that names the
   model ID and says that native output is now in use for this handle. If the native body is an
   error, yield it. Otherwise send the native body once, with the same headers.
5. If the second send fails, map its error in the normal way.

**The sent body decides the stream mode.** The send function returns the metadata of the body that
it sent: `synthesizing_output` and its `notices`. `MessageTranslator::new` uses that
`synthesizing_output`, not the value of the first body. If it used the first value, a native answer
that calls a user tool would fail with "model fired both a real tool and the synthesized output
tool" (`src/stream.rs`, `finish_or_error`). The notices of a body are logged (through
`policy.note`) only when that body is sent. The Bedrock test
`fallback_returns_synthesizing_of_the_sent_request` is copied.

**Cancellation.** One biased `select!` on the cancel token covers the first send, the error-body
read, and the second send, as in the Bedrock `model.rs`. Today the error-body read
(`response.bytes().await`) is outside every cancel `select!`. A cancel at any of these points ends
the stream with no event.

**Concurrency.** If N first requests on a new handle run at the same time, each one can be rejected
once and fall back. Only the first `record_rejection()` logs. A host that builds a new handle for
each request pays one extra round trip on every request. The README states this.

**ADR-10.** ADR-10 says that the provider and the runner never retry automatically. The fallback
does not conflict with it, for the reasons in SMA-839 section 7.4: it sends a *different* request,
it occurs at most once for each request, it is logged, and it never repeats after a transient error.

**Weak contract.** The match on error text can break if Anthropic changes the text. The result is
then the same as on `main`: `ModelError::Rejected`. Rule A still covers the known models. A live
canary (section 9) detects a change of the text.

### 7.5 Request shape on the `Native` path

| Caller input | `ForcedTool` (unchanged) | `Native` |
| --- | --- | --- |
| `JsonSchema { name, schema }` | Synthesized tool + `tool_choice: tool` | `output_config.format = {"type": "json_schema", "schema": <native schema>}`. No synthesized tool. `synthesizing_output = false`. |
| `JsonSchema`, history has `tool_use` / `tool_result`, no user tools | Synthesized tool + `tool_choice: tool` | Same as the row above. **No anchor tool**, no `tools` key (section 2.2). |
| `JsonObject` | Synthesized tool + `tool_choice: tool` | No `output_config.format`. Degrades to text, notice `JsonObjectAsText`. Native output cannot express a free-form object (`{"type":"object"}` is rejected without `additionalProperties: false`, and with it the only valid value is `{}`). |
| `ToolChoice::Required`, with tools or with `JsonSchema` | `tool_choice: any` (or overridden by synthesis) | `tool_choice` omitted, notice `RequiredOmitted` |
| `ToolChoice::Required`, no tools and no `JsonSchema` / `JsonObject` | `tool_choice: any` with no tools; the API rejects it | Local error, as in the Bedrock `native.rs` |
| `ToolChoice::Tool { name }`, `name` is a tool of the request | `tool_choice: tool` | `tool_choice` omitted, notice `ToolOmitted` |
| `ToolChoice::Tool { name }`, `name` is not a tool of the request | `tool_choice: tool`; the API rejects it | Local error, as in the Bedrock `native.rs` |
| `ToolChoice::Auto` | `tool_choice: auto` | `tool_choice: auto` (also with no `tools` key, section 2.3) |
| `ToolChoice::None` | `tool_choice: none` | `tool_choice: none` (also with no `tools` key, section 2.3) |
| `JsonSchema` / `JsonObject` + `ToolChoice::Tool` | Local error (mutually exclusive), as today | **Local error, the same.** |
| `JsonSchema` + `ToolChoice::Required` | Synthesized tool forced; `Required` overridden | `output_config.format`; `Required` omitted |
| User tools + `JsonSchema` | User tools + synthesized tool, forced | User tools + `output_config.format`. The model can call user tools. |
| `effort` set + `JsonSchema` | `output_config = {effort}` | `output_config = {format, effort}` (one object, section 2.2) |
| No `JsonSchema` / `JsonObject` / `Required` / `Tool` | Body of today | **Byte-equal to the `ForcedTool` body.** This protects the prompt-cache prefix and the thinking-block binding. |

**The conflict error stays on both paths.** `validate_conflict` runs before the path matters. The
native path would drop the `Tool` choice anyway, so the error removes no function. The result is
then the same on every handle: one `ModelRequest` never gives an error on a new handle and a stream
on a handle that learned. (Bedrock has this state-dependent behavior and documents it; this crate
avoids it.)

`ToolChoice::Required` and `ToolChoice::Tool` are omitted with a notice, as on Bedrock. Sven decided
this for SMA-839 on 2026-11-21. Omitting keeps agents running but weakens a "must call a tool"
contract. A `Tool { name }` that names a handoff transfer tool is also omitted, so the model can
answer without the handoff. The README states this.

The `strict` flag on `ResponseFormat::JsonSchema` has no effect on the native path. The `name` is
not sent (the direct API format has no name field). `validate_tool_names` (the reserved synthesized
name) still runs on both paths.

**Prompt cache.** On the forced path, `CacheStrategy::Tools` / `SystemAndTools`, and a `CacheHint`
system breakpoint with no system text, mark the synthesized tool (`translate/cache.rs`). On the
native path there is no synthesized tool: the marker goes to the last user tool, or there is no
tools marker when the body has no tools. It is not verified whether a change of
`output_config.format` invalidates the prompt cache. The forced path has a similar cost, because
`tools` changes on the finalizing turn.

### 7.6 Native output schema

Copy `crates/paigasus-helikon-providers-bedrock/src/translate/native_schema.rs` into this crate as
`src/translate/native_schema.rs`, with its unit tests. Change only the docs: replace "Bedrock" with
the direct Anthropic API, and name the Bedrock file as the source, so that a later fix in one copy
can be checked in the other.

The rules stay as in the Bedrock copy, because the probed limits are the same (section 2.4):

- add `additionalProperties: false` to an object node that has none, with the documented exceptions
  (`allOf` members, nodes next to `oneOf` / `anyOf`, `const` / `enum` subtrees, a `required` name
  that `properties` does not declare),
- rename `oneOf` to `anyOf`,
- remove `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `multipleOf`, `maxItems`,
  `uniqueItems`, `minItems` greater than 1, `not`, `if`, `then` and `else`,
- pass through the shapes with no safe rewrite (maps, `patternProperties`, `propertyNames`,
  `prefixItems`, the boolean schema `true`, the empty schema `{}`, a recursive `$ref`). The API then
  rejects the request with a clear message (section 2.4).

`if` / `then` / `else` are removed although the direct API accepts them. The rewrite does not
recurse into them, and an `additionalProperties: false` next to `then` would forbid the properties
that only `then` declares. The core does not evaluate the schema (it deserializes the result into
the output type), so keeping them gives no real gain. `schemars` derive output does not contain
them.

**Shapes with no safe rewrite are a regression for some types on these handles.** An output type
with a map field or a recursive type works on the forced path, but fails with HTTP 400 on the
native path. This is the same as on Bedrock (SMA-839). The alternative (send no format for such a
schema and let the repair turn handle it) is not used, for parity with Bedrock. The README states
this.

A copy is a call of this design: a shared function would need new public API in
`paigasus-helikon-core` and a version cascade, and the two APIs can drift.

The removed limits are not enforced by the API. The core does not evaluate the JSON schema; it
checks that the result deserializes into the output type.

### 7.7 Capabilities

`KNOWN_MODELS` stays unchanged: `structured_output: true` for all three models. On the `Native` path
`JsonSchema` works, so the flag is true. `JsonObject` degrades to text on these handles; the core
flag has no separate value for it. The README states this.

### 7.8 Release

This is a `fix(providers)` change in one crate. It does not use new `paigasus-helikon-core` API, so
`core` gets no bump. Do not bump any version by hand; release-plz bumps the crate and the facade.

## 8. Docs

- **Crate README** (`crates/paigasus-helikon-providers-anthropic/README.md`): add a section on the
  native path. It names the three models and `ExtendedThinking::Enabled`, the runtime fallback, its
  per-handle scope and its cost with concurrent first requests or one handle for each request, the
  schema rules of section 7.6, the shapes that the API rejects (and that they worked on the forced
  path), that removed limits are not enforced on the server, `JsonObject` degrading to text, that
  `Required` / `Tool` are omitted with a warning (also a handoff transfer tool), the local errors of
  section 7.5, and that user tools stay callable when `JsonSchema` is set.
- **Crate docs**, `src/lib.rs`: the `# Errors` section (an HTTP 400 can now start the fallback) and
  the `effort` note (`output_config` can now also hold `format`).
- **Code comments**: the comment in `src/stream.rs` that names SMA-848 and asks for a probe; the
  module doc of `src/translate/response_format.rs`.
- **mdBook**, `docs/book/src/concepts/model-providers.md`, Anthropic section: add a short paragraph
  with the same facts, in the style of the Bedrock paragraph.
- **mdBook**, `docs/book/src/concepts/structured-output-builder.md`: the sentence "Anthropic uses
  schemas as-is" is false on the native path. Correct it.
- `mdbook build docs/book` and `npx markdownlint-cli2` must stay clean.
- **Probe scripts**: commit both scripts under `docs/superpowers/probes/`. They read the key from
  the environment and write results to a temporary folder.

## 9. Tests

### Unit tests (CI)

- `rejects_forced_tool_choice`: `true` for `claude-sonnet-5-5`, `claude-opus-5-5`,
  `claude-fable-5-2`, a dated form, an upper-case form, and the gateway forms of section 7.3.
  `false` for `claude-sonnet-5`, `claude-opus-5`, `claude-haiku-5-5`, `claude-fable-5`,
  `claude-fable-5-1`, `claude-sonnet-4-6` and `""`.
- Policy: `path()` for each combination of the three inputs; `Adaptive` and `Disabled` give
  `ForcedTool`; `record_rejection()` returns `true` only once, also from two threads; each notice
  logs once; the notice texts name thinking when `manual_thinking` is set.
- Request bodies on the native path, one for each row of section 7.5. Each asserts that no
  `tool_choice` of type `any` or `tool` and no tool named `__paigasus_structured_output__` is
  present.
- A Haiku 4.5 handle with `Enabled` and `JsonSchema` gives the native body. A Haiku 5.5 handle with
  `Adaptive` and `JsonSchema` gives the forced body.
- A body for a Sonnet 5 and a Haiku 5.5 config with `Disabled` still has the synthesized tool and
  `tool_choice: tool` (anti-goal 3). The existing snapshot files stay byte-identical.
- For requests with no `JsonSchema` / `JsonObject` / `Required` / `Tool`, the native body and the
  forced body are byte-equal.
- `output_config` merge: `effort` + `JsonSchema` gives one object with both keys.
- Prompt cache on the native path: native versions of
  `structured_output_tool_takes_marker_and_typed_entry_unchanged`, with user tools (the marker is on
  the last user tool), with no tools (no tools marker), and the four-marker limit.
- The conflict error: `json_schema_plus_caller_tool_choice_tool_returns_synchronous_other` holds on
  a forced handle and on a native handle.
- `native_output_schema`: the copied Bedrock tests, unchanged.
- Classifier: the exact rejection matches. Near misses do not match: the thinking text, an
  `output_config.format.schema` rejection, other statuses, other error types.
- Fallback function, with fakes for the send: a rejection, then a second send of the native body;
  the flag is set; other 400 errors do not fall back; a request without a native body does not
  fall back; a second rejection is returned as `ModelError::Rejected`; a native build error is
  yielded only on fallback; the returned `synthesizing_output` is the one of the sent body.

### Integration tests (CI, `wiremock`)

`wiremock` is a dev-dependency already, and `tests/structured_output.rs` drives `invoke` against it.

- **Rule B end to end**, with `claude-sonnet-4-6` (not in rule A): the first POST gets the 400
  rejection JSON; the second POST gets an SSE body with JSON text. Assert: two requests received;
  the second body has `output_config.format`, no forced `tool_choice`, and the same headers; the
  events are `TokenDelta` JSON followed by `Finish(Stop)`; a second `invoke` on the same handle
  sends one native request.
- A native answer that calls a user tool after a fallback gives a tool call, not the "both tools"
  error.
- A case in `tests/cancellation.rs` that cancels after the first (rejected) response and before the
  second send: no event.

Run the exact CI gates: `cargo test --workspace --all-features`,
`cargo clippy --workspace --all-features --all-targets -- -D warnings`, and
`cargo build -p paigasus-helikon-providers-anthropic`.

### Live tests (manual, `#[ignore]`, in `src/live_round_trip.rs`)

Sven runs these with `ANTHROPIC_API_KEY`. Each structured-output test runs two times: with the
crate's Sonnet 5.5 configuration (`Adaptive` + `Effort::Max`, as `make_model` does) and with
`Disabled`.

- **Canary (raw HTTP, like `count_dropped`):** a forced body to `claude-sonnet-5-5` gets a 400 for
  which the classifier returns `true`. A forced body with `thinking: enabled` to `claude-haiku-4-5`
  gets the thinking text. The canary stays valid after the fix and detects a change of the text.
- **Acceptance:** structured output through `AnthropicModel` returns valid JSON on
  `claude-sonnet-5-5`, `claude-opus-5-5` and `claude-fable-5-2` (native), on `claude-haiku-4-5`
  with `Enabled` (native), and on `claude-sonnet-5` (forced path).
- The finalizing-turn shape: a history with `tool_use` and `tool_result`, no tools, and
  `JsonSchema`, on Sonnet 5.5. It returns valid JSON.
- A schemars-derived type on Sonnet 5.5: `u32` and `u8` fields, a nested struct, an `Option<Enum>`,
  an `Option<Struct>`, an `f64`, and a `#[serde(default)]` field. It returns valid JSON.
- Rule B: a test inside the crate that turns rule A off, sends `JsonSchema` to Sonnet 5.5, and
  asserts one rejection, the flag set, and valid JSON.

## 10. Left to the builder

- Names of the types, functions and fields.
- The exact layout of the policy next to `Config`.
- How `invoke` is restructured, within section 7.4.
- The exact `warn!` texts.

## 11. Spec challenge (2026-12-10) — what changed

The `spec-challenger` verdict was APPROVE WITH CHANGES. Folded in:

- **BLOCKER, thinking:** probe 2 measured it. Only `Enabled` makes the API reject a forced choice;
  the text is different, so rule B does not catch it. Added the `manual_thinking` input (7.2).
- Probe 2 also found that **Fable 5.2** rejects a forced choice. Added to rule A (7.3).
- The stream mode and the notices come from the sent body (7.4).
- `if` / `then` / `else` are removed, as on Bedrock (7.6).
- The conflict error stays on both paths (7.5).
- Both bodies are built in `invoke`; the stream owns no request (7.4).
- One cancel `select!` covers the error-body read (7.4).
- Native-path guards as on Bedrock, and the handoff case in the README (7.5).
- `tool_choice` without `tools`: probed, accepted (2.3).
- Prompt-cache tests and a byte-equality test (9).
- A `wiremock` integration test of rule B and a cancellation case (9).
- Live tests with the crate's real Sonnet 5.5 configuration; a canary in place of a red test (9).
- More schemars keywords probed (2.4); the docs list extended (8); gateway ID forms in the tests
  (7.3, 9); the cost of rule B with concurrent requests (7.4).

Not folded in:

- Prompt-cache invalidation by `output_config.format`: not verified, stated as unknown (7.5). It
  does not change the design.
- Map and recursive types fail with HTTP 400 on the native path: kept for parity with Bedrock and
  stated in 7.6 for Sven's decision at the spec gate.

## Revision 2 (2026-12-11): closed-schema transform

This revision replaces section 7.6 and the schema parts of sections 8 and 9. It applies to both
copies of `translate/native_schema.rs` (Anthropic and Bedrock). The two copies stay identical,
except for the `//!` lines (R2.9). Sven made two decisions on 2026-12-11:

1. Redesign the rewrite in this PR. The output must be inside the API subset, and it must accept
   the same values as the input schema.
2. A schema with no such form fails early with a clear error. No request is sent with it.

A spec challenge on 2026-12-11 gave APPROVE WITH CHANGES with one BLOCKER. Sven triaged it. R2.11
lists what changed.

### R2.1 Probe facts (2026-12-11)

Model `claude-sonnet-5-5`. The direct API (`output_config.format`, `json_schema`) and Bedrock
(`ConverseStream`, `outputConfig.textFormat`, `global.anthropic.claude-sonnet-5-5`, `us-east-1`)
gave identical results for all 14 cases. Bedrock also matched the direct API for cases 15 to 58
(see below). Bedrock wraps the same message in a
`ValidationException`. "Closed" means `additionalProperties: false`. The probe recorded only the
HTTP status and the error text, not the returned value.

| Case | Schema shape | Result |
| --- | --- | --- |
| 01 | A property node with `properties` and `required`, no `type`, no `additionalProperties` | 400 `Invalid schema: Schema type is missing for schema: {...}` |
| 02 | Root `anyOf` with one typed object branch, no `additionalProperties` | 400 `For 'object' type, 'additionalProperties' must be explicitly set to false` |
| 03 | Root `anyOf` and root `$defs`; the branch has `$ref` beside closed `properties` | 400 `For 'anyOf', '$defs' is not supported` |
| 04 | The same as 03, but the branch is untyped and open | 400 `For 'anyOf', '$defs' is not supported` |
| 05 | Root `anyOf` of closed typed branches; the `$ref` target is inlined into each branch | **200** |
| 06 | `allOf` of two closed typed objects (`{a}` and `{b}`, each requires its property) | **200** |
| 07 | Typed closed parent with no `properties`, and `allOf` of two untyped open members `{a}` and `{b}` (no `$ref`) | **200** |
| 08 | Closed typed parent `{id}` beside `anyOf` of one closed branch `{x}` | 400 `For 'anyOf', 'additionalProperties, properties, required, type' is not supported` |
| 09 | `additionalProperties` is a schema (a map) | 400 `For 'object' type, 'additionalProperties: object' is not supported. Please set 'additionalProperties' to false` |
| 10 | `patternProperties` | 400 `For 'object' type, property 'patternProperties' is not supported` |
| 11 | Typed object with a `const` object value | 400 `Schema type 'const - complex' is not supported` |
| 12 | Typed object with `additionalProperties: true` | 400 `For 'object' type, 'additionalProperties: true' is not supported. Please set 'additionalProperties' to false` |
| 13 | A root `$defs` entry that is untyped and open, referenced by a property | 400 `Invalid schema: Schema type is missing for schema: {...}` |
| 14 | `allOf` of a `$ref` member and a closed member | 400 `Invalid schema: Cannot merge allOf schemas: schema 0 contains $ref. Consider resolving $ref before using allOf` |

Earlier facts that stay true: `oneOf` gives `Schema type 'oneOf' is not supported` (the rewrite
renames it to `anyOf`). A root `type: object` with `$defs`, and a `$ref` from a property, is
accepted. `Option<T>` as `anyOf: [{"$ref": ...}, {"type": "null"}]` is accepted. `$defs` beside a
root `type: object` is accepted. Only `$defs` beside a root `anyOf` is rejected (cases 03, 04).

**Cases 06 and 07 show that the API does not use JSON Schema semantics for `allOf`.** Under JSON
Schema, case 06 accepts no value: member `{a}` forbids `b`, and member `{b}` requires `b`. Case 07
accepts no value either: the parent allows no property, and the members require `a` and `b`. The
API accepted both. Thus the API merges `allOf` members as a union of structs. The transform does
not rely on this merge (R2.3).

**Probe evidence is kept.** The builder commits the case files (`cases.jsonl` with cases 01 to 14,
`cases2.jsonl` with 15 to 36, `cases3.jsonl` with 37 to 55) and the two runners (`probe.sh`,
`probe-bedrock.sh`) under `docs/superpowers/probes/`, with a date prefix, as a task of the plan.
The runners send `max_tokens: 2000`. They record the response body of each case and print the
status, the `stop_reason` and, for the direct API, the request ID (the `request-id` header). The
Bedrock probe records no request ID: the CLI `--debug` log holds the session token, so it is not
used. They never print a key. The builder validates each returned value against S
and S' (a small test or script).

**Results of cases 15 to 55 (2026-12-11, Sven).** Direct API only, `claude-sonnet-5-5`,
`max_tokens: 2000`, runner `probe.sh` with `CASES=cases23.jsonl` (`cases2.jsonl` then
`cases3.jsonl`). The response bodies are in the probe folder (`out-anthropic/001.json` to
`041.json`); they are committed with the case files. Each 200 has `stop_reason: end_turn`. Each
error is HTTP 400 `invalid_request_error`. A text that starts with `output_config.format.schema:`
is shortened to `schema:`. Bedrock ran these cases on 2026-12-12 (see the note after the table).

| Case | Schema shape | Result |
| --- | --- | --- |
| 15 | Root `anyOf` with `$schema` and `title` | 200 |
| 16 | Root `anyOf` with `description` | 200 |
| 17 | Property `anyOf` with `description` and `default: null` | 200 (`{"o":null}`) |
| 18 | Case 08 after distribution: closed branches with the parent property `id` | 200 |
| 19 | Leaf `allOf` of `{string, pattern ^a}` and `{string, format date}` | 200, but the value `"3386-01-01"` breaks `pattern ^a` |
| 20 | Adjacently tagged: nested `anyOf` inside a branch property | 200 |
| 21 | Externally tagged: string `enum` branch and closed object branch | 200 |
| 22 | `minProperties` / `maxProperties` on a closed object | 400 `schema: For 'object' type, property 'minProperties' is not supported` |
| 23 | `dependentRequired` on a closed object | 400 `schema: For 'object' type, property 'dependentRequired' is not supported` |
| 24 | `type: ["object", "null"]` with closed `properties` | 200 |
| 25 | Root `anyOf` with 40 closed branches | 400 `The compiled grammar is too large, which would cause performance issues. Simplify your tool schemas or reduce the number of strict tools.` |
| 26 | One closed struct (with one `anyOf` `[string, null]` property) inlined at 30 properties | 400 `Schemas contains too many parameters with union types (30 parameters with type arrays or anyOf). This causes exponential compilation cost. Reduce the number of nullable or union-typed parameters (limit: 16 parameters with unions).` |
| 27 | `enum` with strings and `null`, no `type` | 200 |
| 28 | `const` string, no `type` | 200 |
| 29 | Closed object with `properties: {}` | 200 (`{}`) |
| 30 | Closed object with no `properties` key | 200 (`{}`) |
| 31 | Array of closed objects | 200 |
| 32 | Array of `anyOf` [closed object, `null`] | 200 |
| 33 | `anyOf` directly inside `anyOf` | 200 |
| 34 | Property `anyOf` with `title` | 200 |
| 35 | `unevaluatedProperties: false` on a closed object | 400 `schema: For 'object' type, property 'unevaluatedProperties' is not supported` |
| 36 | 12 levels of nested closed objects | 200 |
| 37, 38 | Root string `enum`; root `anyOf` of `const` strings | 200 (`"A"`) |
| 39 | Root array of closed objects | 200 |
| 40 | Root `{"type": "null"}` | 200 (`null`) |
| 41 | Root `type: ["string", "null"]` | 200 |
| 42 | Root `integer` | 200 |
| 43 | `type: ["string", "number"]` with `pattern` (the `Decimal` shape) | 200 (`"42.5"`) |
| 44 | `default` with an object value | 200 |
| 45 | `examples` with an object value | 200 |
| 46 | `default` with an array value | 200 |
| 47 | 40 optional properties | 400 `Schemas contains too many optional parameters (40), which would make grammar compilation inefficient. Reduce the number of optional parameters in your tool schemas (limit: 24).` |
| 48 | 30 required properties, each `anyOf` `[string, null]` | 400, the union text of case 26 (30 parameters, limit 16) |
| 49 | 30 required properties, each `type: [string, null]` | 400, the union text of case 26 (30 parameters, limit 16) |
| 50 | `anyOf` of `allOf`, open untyped members `{id}` and `{x}` | 200 (`{"id":"1","x":"a"}`) |
| 51 | `anyOf` of `allOf`, closed typed members `{id}` and `{x}` | 200 (`{"id":"a","x":"b"}`) |
| 52 | Leaf `allOf` (`pattern ^a`, `pattern b$`) beside `type: string` | 200 (`"ab"`) |
| 53 | About 2 011 schema nodes | 400, the grammar text of case 25 |
| 54 | About 5 011 schema nodes | 400, the grammar text of case 25 |
| 55 | About 10 011 schema nodes | 400 `schema: Invalid schema: Schema exceeds the maximum of 10000 subschemas.` |

| 56 | Distributed flattened parent: 3 closed branches, each with the same 10 optional properties (30 copies, 10 names) | 400 `Schemas contains too many optional parameters (30)` (limit 24) |
| 57 | Case 26 with a kept definition: one definition with one union property, referenced by 30 properties | 200 |
| 58 | One definition with one optional property, referenced by 30 properties | 200 |

**Bedrock results of cases 15 to 58 (2026-12-12).** The owner ran `probe-bedrock.sh` (`Converse`,
`global.anthropic.claude-sonnet-5-5`, `us-east-1`) for cases 15 to 58. Bedrock gave the same
accept or reject verdict as the direct API for every case, with matching error messages. This
includes the limits: 16 union-typed properties, 24 optional properties, the grammar size and 10 000
subschemas. Bedrock returns each of them as a `ValidationException`. Cases 56 to 58 ran on both
APIs. They show that the API counts distributed copies (case 56) and counts a kept definition one
time (cases 57, 58). No proof case is contradicted. The README of the probe folder has the full
tables.

The direct-API request IDs are in the owner's run log and in the committed bodies. They are not
copied here. The Bedrock probe records no request ID (see above).

What these results decide:

- **Annotations beside `anyOf`** (`$schema`, `title`, `description`, `default`) are accepted (cases
  15, 16, 17, 34). The transform keeps them on the `anyOf` node (R2.4 step 6).
- **Non-object roots** are accepted: a string `enum`, an `anyOf` of `const` strings, an array, `null`,
  a type array, `integer` (cases 37 to 42).
- **The `Decimal` shape** (`type: ["string", "number"]` with `pattern`) is accepted (case 43).
- **Complex `default` and `examples`** are accepted (cases 44 to 46). Only a complex `const` or
  `enum` is rejected (case 11).
- **`minProperties`, `maxProperties`, `dependentRequired` and `unevaluatedProperties`** are rejected
  (cases 22, 23, 35). They join the early-error list (R2.5). `unevaluatedProperties: false` is
  converted where that is exact (R2.4, row `unevaluated_closed`).
- **Leaf `allOf`** is accepted (cases 19, 52). Case 19 shows that the API does not enforce every
  constraint: the value breaks `pattern`. The transform is about the schema; the API's enforcement
  is not a property of S'. The core does not validate the schema either (section 7.6).
- **The API's `allOf` is a union of structs** (cases 50, 51): with closed members `{id}` and `{x}`,
  the API returned `{"id":"a","x":"b"}`, which JSON Schema rejects. This confirms R2.3: the
  transform merges by itself and does not send an `allOf` of object nodes.
- **`anyOf` directly inside `anyOf`** is accepted (case 33). The transform does not need to flatten
  it.
- **Grammar limits** exist (cases 25, 26, 47 to 49, 53 to 55). See R2.5.1.

### R2.2 Why the old invariant was wrong

The old invariant was: "add `additionalProperties: false` only where it cannot reject a valid
value; keep every other object node open". The probe shows that the API rejects an open object
node and an object node with no `type` (cases 01, 02, 13). The one exception is an `allOf` member
with no `$ref` (case 07): the API merges `allOf` itself, with its own semantics (R2.1). Thus nearly
every node that the old rules kept open makes the API reject the whole request. The old rules made
the internally tagged enum, the flattened struct and the `allOf` shapes fail with HTTP 400 on the
native path.

The API also rejects keywords beside `anyOf` (case 08), `$defs` beside a root `anyOf` (cases 03,
04) and a `$ref` inside `allOf` (case 14). The old rewrite passed all these through.

These old rules go away completely:

- every "stays open" rule: `allOf` members, a node beside `oneOf` / `anyOf`, flattened nodes and
  their branches, `const` / `enum` subtrees, a `required` name that `properties` does not declare,
  ref compositions, shared property names, array compositions, components with unknown names;
- the open-target tracking of `$ref` (`Ctx`, `forced_open`, `seen`, `def_names`, `def_items`, the
  fixpoint loop);
- the wrap of `oneOf` beside `anyOf` (both become `anyOf` sources, R2.4 step 1);
- the pass-through of maps, `patternProperties`, `propertyNames`, `prefixItems`, "any value"
  schemas and a recursive `$ref`. These now give the early error (R2.5).

These old rules stay: the removal of `REMOVED_KEYWORDS` and of `minItems` greater than 1, the
rename of `oneOf` to `anyOf`, and the decoding of a `$ref` fragment (percent escapes, then `~1` and
`~0`).

### R2.3 The new invariant

The transform is `T(S)`. **The semantics of S are JSON Schema 2020-12 semantics** (also 2019-09).
`allOf` is a conjunction, as in the `jsonschema` crate, not the union of structs that the API uses
(R2.1). For a declared draft-07 or older (`$schema`), keywords beside `$ref` are ignored, as that
draft says. For each S, one of two results is true:

- `T(S)` returns an error (R2.5), and no request is sent.
- `T(S)` returns a schema S' with both properties below.

**Property 1: S' is inside the API subset.**

- Each object node has `type: "object"` (or a `type` array that contains `"object"`) and
  `additionalProperties: false`. An object node is a node with `properties`, `required`,
  `additionalProperties` or an object `type`.
- A `$ref` in S' is a plain `$ref` (no other keyword) to a whole entry of the root `$defs` or
  `definitions`, and it is not inside an `allOf`. S' has root `$defs` or `definitions` only when the
  root is `type: "object"`. No other node has `$defs` or `definitions`. Each kept entry satisfies
  property 1 itself. These forms are proven: a root `type: object` with `$defs` and a `$ref` from a
  property (the earlier live tests) and `Option<T>` as `anyOf: [{"$ref": ...}, {"type": "null"}]`.
- An `allOf` in S' has only leaf members: no member is an object node or has `anyOf`. The proof
  for a leaf `allOf` is probe case 19 (and case 52 for an `allOf` beside other keywords). Cases 06
  and 07 are not a proof, because their semantics are the API's own (R2.1).
- A node with `anyOf` has no other keyword, except the proven annotations `$schema`, `title`,
  `description` and `default` (cases 15, 16, 17, 34).
- S' contains no keyword from the error list of R2.5.

**Property 2: S' accepts the same values as S.** There are four documented differences. Sven
must confirm differences 3 and 4 (R2.10, question 1):

1. The removed limit keywords (`REMOVED_KEYWORDS`, `minItems` greater than 1) are not enforced.
   S' accepts more values. This is the documented loss of section 7.6. `if` / `then` / `else` stay
   in this group only when they have no object keyword (R2.5).
2. `oneOf` becomes `anyOf`. When two branches overlap, S' accepts more values. This is the
   documented loss of section 7.6.
3. An object node with no `additionalProperties` gets `additionalProperties: false`. S' then
   rejects a value that has a property that S does not declare. The API requires this (case 02).
4. A node with object keywords and no `type` gets `type: "object"`. S' then rejects a non-object
   value at that node. The API requires this (case 01). The merge removes most untyped nodes
   first, so this difference applies only to a stand-alone untyped node.

A builder must not add a fifth difference. Any other construct that the subset cannot express
exactly gives the early error.

**Consequence for cases 06 and 07.** As written, both accept no value under JSON Schema. The
transform gives the error `allOf` for them by design, although the API accepts them.

### R2.4 The transform

**Representation.** The transform works on an internal node type, not on `serde_json::Value`. A
node holds its keywords, a list of `anyOf` sources (each source is a list of branches), a flag
`unevaluated_closed`, and the input pointer of its origin. A JSON object can hold only one `anyOf`;
the list holds more than one until step 5. Step 9 serializes the node to `Value`.

**Subschema positions.** The transform walks only these positions: the values of `properties`;
`items` in the schema form; the members of `allOf`, `anyOf` and `oneOf`; a `$ref` target. A
property named `$ref`, `$defs`, `definitions` or `allOf` is a name, not a keyword. The transform
never walks the values of `const`, `enum`, `default` and `examples`. The existing test
`native_schema_keeps_property_names_and_values_that_match_keywords` stays.

**Pointers.** Each error and each removed branch names an RFC 6901 pointer into the **input**
document, with the input keyword name (`oneOf`, not `anyOf`). The pointer `""` is written as `#`.
When a node is inside a `$defs` entry, the pointer points into that entry. A merge error reports
the pointer of the node where the merge started.

**Determinism.** The same input bytes give the same output bytes. `serde_json` in this workspace
has no `preserve_order`, so `Map` is sorted. The transform uses no `HashMap` iteration. The branch
order of a product is: the branches of the first source, each combined with the branches of the
next source, in input order. A test runs the transform two times and compares the bytes.

**Property order.** The native schema lists the properties of each object in input order.
Constrained decoding writes the fields in this order, so an app that turns on
`serde_json/preserve_order` (schemars then keeps the declaration order) gets the fields in
declaration order, for example `reasoning` before `answer`. The forced-tool path keeps this order
too. A node read from the input keeps the order of its `properties` object. A merge of `allOf`
members, a distributed product or any other combination keeps the order of the first member, then
adds each new name in the order in which it first appears in the later members. The own keywords
of a node are the first member. Step 3 merges the plain properties before step 5 distributes the
`anyOf` and `oneOf` sources. So the plain properties of all members come first, in the order of
the members and of first appearance. The properties of a distributed `anyOf` or `oneOf` branch
follow them. For example, an `allOf` with the members
`{"anyOf":[{"properties":{"b":{"type":"string"}}}]}` and `{"properties":{"a":{"type":"string"}}}`
gives `a, b`. The transform keeps the order in an `IndexMap`, so it does not
depend on `preserve_order`: without it, `serde_json` sorts the input and the output keys, and the
output does not change. The order does not change an equality: two nodes that differ only in the
property order are equal.

**Runaway guard.** One counter of created nodes runs through steps 2, 3 and 5, also for nodes that
a later step discards. The transform stops with the error `size` (pointer `#`) as soon as the
counter goes above 100 000. It does not build the full output first. The guard only protects memory
and time against a runaway inlining or product. The API rejects a schema above 10 000 subschemas
(case 55), and its grammar limit is lower (cases 25, 53). The guard is ten times the API maximum,
so it never rejects a schema that the API could accept, also when intermediate nodes are counted.
The API's own limits decide the rest (R2.5.1).

A copy of a branch into a product combination counts its nodes, the same as a `$ref` copy.

**Depth bound.** The steps recurse on the input, and a stack overflow aborts the process: no
error can catch it. The transform therefore runs on its own scoped thread with an 8 MiB stack, not
on the caller's thread. The caller can be the Windows main thread (1 MiB) or a current-thread Tokio
runtime. A panic on the transform thread is raised again on the caller's thread. When the thread
cannot start, the transform returns the error `thread` at `#` and sends no request. It does not run
on the caller's thread, because that stack can be too small. The own thread covers the transform only:
the caller still drops and serializes the result on its own thread, and these `serde` recursions
use small frames for each level. Three bounds keep each step inside a
2 MiB thread stack (the default stack of a spawned thread and of a Tokio worker), also in a debug
build, so the transform thread has a large margin. Each bound gives the error `size` at the input
pointer of the node where it stops, before any request. These bounds are not the runaway guard:
the guard counts created nodes, and its error is always at `#`.

1. **JSON depth.** Step 0 gives `size` for an object or array in the input that is nested deeper
   than 128 levels, with the root at 1. The check covers every value, also outside the subschema
   positions (for example a deep `default` or an unreferenced `$defs` entry), because the steps
   copy, compare and drop `serde_json` values with a recursion. The check uses a loop.
   `serde_json::from_str` accepts at most 127 levels, so a parsed input always passes.
2. **Walk depth.** Step 0 gives `size` at a node whose depth on the walk path is above 256. The
   depth counts the nested subschema positions and the `$ref` targets, with the root at depth 1.
   The walk keeps the height of each finished target. When a path reaches a finished target, the
   height counts on that path too, and a path that it makes too deep is walked again to find the
   node. So the bound applies to the input with each `$ref` replaced by its target, and the node
   trees of the later steps are not deeper. The search in `then` and `else` uses a loop.
3. **Stack budget.** Each recursive function of steps 1 to 8 (`parse`, `walk`, `children`,
   `settle`, `fold`, `distribute`, `combine`, `both`, the read of a `$ref` target, the step 2
   walk and `visit`) counts a fixed frame size while it runs. The sum is per thread, so the
   nested steps (a target that is read inside a merge inside step 2) add up. The transform gives
   `size` when the sum goes above 1 MiB. The budget is measured against the transform's own
   thread, not the caller's thread. Each frame size is the largest stack that a debug build uses
   for that function, measured on aarch64 macOS. A release build uses less. On a 2 MiB thread,
   the other 1 MiB is for the frames below the transform, for the frames that are not counted
   (`to_value`, step 9, and the copies and drops of nodes and values, each bounded by item 1,
   item 2 or a counted recursion), and for a compiler that makes larger frames.

The step 2 walk inlines a chain of aliases (a target that is a plain `$ref` again) in a loop, so
the alias chain of a review finding (each target finished before, then one `allOf` member that
inlines the whole chain) is bounded by item 2 and uses no stack for each alias.

Each bound is a function of these constants only, so it is the same on each platform. The tests
run the deepest accepted input of each recursion on a 2 MiB thread, and one more level gives
`size`. A further test calls the transform with these inputs from a thread with a 256 KiB stack,
and gets the same results as on a 2 MiB thread:

| Input (one level) | Accepted levels | Bound that stops the next level |
| --- | --- | --- |
| Nested objects (`properties`) | 63 | JSON depth |
| Nested `items` | 67 | Stack budget |
| Nested `allOf` or `anyOf` in a property | 62 | Stack budget |
| A merge of two nested objects | 41 | Stack budget |
| A flattened `anyOf` in each branch | 31 | Stack budget |
| A chain of `$ref` beside `description` | 34 | Stack budget |
| A chain of property `$ref` beside `description` | 22 | Stack budget |
| A chain of objects under a root that is not an object (each `$ref` inlined) | 108 | Stack budget |
| A chain of aliases | 253 | Walk depth |

A struct with a documented field of a struct type is a property `$ref` beside `description`, so a
schema with more than 22 such levels gives `size`. A plain property `$ref` is kept in `$defs`, so
it uses no stack for each level: the 40-level shared-definition test schema passes.

**Step 0. Check the input.** Walk the reachable input one time, from the root, through the
positions above and through `$ref` targets. Give the R2.5 errors that the input shows directly:
the forbidden keywords, a complex `const` / `enum` value, a non-root `$id`, `$anchor`,
`$dynamicRef`, `$recursiveRef`, a ref that is not local or does not resolve, and a recursive ref.
Resolve each `$ref` against the original input (not against a rewritten node). Decode the fragment
as today, then normalize the pointer. Cycle detection keeps a stack of the expanded targets, and
the root (`#`) is on the stack. A ref to a target on the stack is a recursive type, and it gives the
error `$ref`. This holds also for a cycle of plain refs that step 2 would keep: section 2.4 proves
that the API rejects a recursive `$ref` (`Circular reference detected`), so decision 2 (no request
with such a schema) applies. An unreferenced `$defs` entry is not walked, also when it contains a
map.

**Step 1. Normalize keywords.**

- A node `{"not": {}}` (also with annotations) is the schema `false`. Read it as `false` before the
  next rule removes `not`.
- Remove `REMOVED_KEYWORDS` and `minItems` greater than 1, as today. Remove `$schema`, `$comment`
  and the root `$id`.
- Rename `oneOf` to `anyOf`. A node with both `oneOf` and `anyOf` gets two `anyOf` sources.
- "Any value": a node that has only annotations (`title`, `description`, `default`, `examples`,
  `deprecated`, `readOnly`, `writeOnly`) after this step accepts any value. This includes `true`,
  `{}`, and the schemars forms `{"description": "..."}` and `{"default": null}` of a
  `serde_json::Value` field. Mark the node `Any`.
- `false` and an empty `enum` accept no value. Mark the node `Never`.

**Step 2. Keep or inline each `$ref`.** Sven decided on 2026-12-11 to keep the root definitions
where the API accepts them (ruling 6). Inlining copies a definition at each use, and the API counts
union-typed and optional properties, and grammar size, over the whole schema (case 26). Rules:

- **Keep** a plain `$ref` (no other keyword) to a whole root `$defs` or `definitions` entry when it
  is a property value, an `items` schema or an `anyOf` branch, and the root is `type: "object"`
  after step 7. The kept entry gets the same transform as the root (steps 1 to 9), one time.
- **Inline** in every other case:
  - a `$ref` with other keywords (a ref composition). The node keeps its own keywords and gets one
    more `allOf` member: a copy of the target. The own annotations of the node (the field
    `description`) thus win over those of the target (the struct `description`);
  - a `$ref` inside an `allOf` (case 14);
  - a `$ref` that a merge reaches: a member of `allOf`, a branch that step 5 distributes into, and a
    property schema that `M` merges with another schema;
  - a `$ref` to a pointer that is not a whole root entry;
  - every `$ref` when the root is not `type: "object"` (cases 03, 04: `$defs` beside a root `anyOf`
    is rejected). Non-object roots (cases 37 to 42) then have no `$defs`.
- Inline the transformed form of the target, so a target used both plain and merged gets one
  transform and one copy for each merge.
- After this step, remove `$defs` and `definitions` from every node except the root. At the root,
  keep only the entries that a kept `$ref` reaches (directly or through other kept entries). An
  entry that only merges used is removed.
- Each inlined node counts against the runaway guard.

**Steps 3 and 5 run to a fixpoint.** They run on the root and on each kept root entry. Work bottom-up. At each node, merge `allOf` (step 3), then
distribute `anyOf` (step 5). The result of a merge can again have `allOf` members or `anyOf`
sources beside value keywords (for example, the merge of two property schemas, one with `anyOf`).
Run steps 3 and 5 on that result again, until the node has no non-leaf `allOf` and no `anyOf`
beside value keywords. The runaway guard makes sure that the repetition ends.

**Step 3. Merge `allOf`.** A node with `allOf` is the conjunction of its own keywords (without
`allOf`) and each member. Fold them with the merge `M(a, b)`. `M` with an `Any` side returns the
other side, with the annotations merged. `M` with a `Never` side is `Never`. Otherwise `M` takes the
union of the keywords. For a keyword on both sides, this table decides:

| Keyword on both sides | Result of `M` |
| --- | --- |
| `type` | The intersection of the type sets. A missing `type` is the set of all types. `number` contains `integer`: `{number} ∩ {integer}` is `{integer}`, and `{number, string} ∩ {integer, null}` is `{integer}`. An empty set makes the node `Never`. |
| `properties` | The union of the names. A name on one side keeps its schema. A name on both sides gets `M` of the two schemas (recursive). Then remove each name that a closed side does not allow (row `additionalProperties`). A removed name is a property that the object must not have. |
| `required` | The union. The check is in step 8. |
| `additionalProperties` (`false` on one or both sides) | `false`. A closed side allows only the names of its own `properties`. The merged node allows the intersection of the allowed names of all sides. |
| `unevaluated_closed` (from `unevaluatedProperties: false`) | The flag is true when one side has it. The flag becomes `additionalProperties: false` only when the node has no `allOf` and no `anyOf` source left. Step 5 copies the flag into each branch before it merges the branch. The API rejects `unevaluatedProperties` (case 35), so it never stays in S'. |
| `items` | `M` of the two item schemas (recursive). |
| `anyOf` | The two source lists are joined (one more source). Step 5 distributes them. |
| `const` | Equal values: keep. Different values: `Never`. |
| `enum` | The intersection of the values (JSON equality). Empty: `Never`. |
| `const` and `enum` | The `const` when the `enum` contains it. Else `Never`. |
| `minLength`, `minItems` | The larger value. |
| `maxLength` | The smaller value. |
| `pattern`, `format` | Equal: keep. Different: when the merged type set has no `string`, remove both (they do not apply). Else, when the merged node is a leaf, make the node `allOf: [a, b]` (a leaf `allOf`). Else give the error `allOf`. |
| Annotations | The value of the node itself wins. Else the value of the first member. |
| Any other keyword, different values | When the merged node is a leaf, make it `allOf: [a, b]`. Else give the error `allOf`. |

**`unevaluatedProperties` (schemars output).** schemars renames `additionalProperties: false` to
`unevaluatedProperties: false` beside a flattened `oneOf` (`deny_unknown_fields` with a flattened
enum). The conversion to `additionalProperties: false` is exact when every subschema that can
evaluate a property of the node is merged into it first. Steps 2, 3 and 5 do this: a ref
composition is inlined, `allOf` is merged, and each `anyOf` branch is merged with the flag. A kept
plain `$ref` is never beside other keywords, so it cannot be beside the flag. `then` / `else` with
object keywords give an error (R2.5). Thus the conversion is exact in every shape that the
transform keeps. If a node still has the flag with an applicator that is not merged, step 9 gives
the error `unevaluatedProperties`. A value other than `false` gives that error in step 0.

A conflict that applies to one type only removes that type, not the whole node. Example: a required
name that a closed side does not allow removes `object` from the type set (step 8). The node is
`Never` only when the type set is empty.

**Step 4. Ref compositions.** Steps 2 and 3 together merge a ref composition. This is the schemars
shape of an internally tagged enum variant: the target struct plus the tag property. The result is
one closed object, the same as case 05.

**Step 5. Distribute a flattened node.** A node with one or more `anyOf` sources and other value
keywords is a flattened node. Let `P` be the node without its `anyOf` sources. Replace the sources
with one `anyOf` whose branches are `M(P, B1, B2, ...)`, one for each combination of one branch
from each source (the product). An `Any` branch is the identity: its result is `P`. This is the
schemars output `{"anyOf": [{"oneOf": [...]}, {}]}` for `#[serde(flatten)] x: Option<Enum>`.
Then the node keeps only `anyOf` and the annotations of step 6.

- A branch whose result is `Never` is removed. Removal is exact under JSON Schema. But a schemars
  schema can be stricter than serde (for example, a variant struct with `deny_unknown_fields` in a
  flattened untagged enum). The transform therefore returns the pointer of each removed branch. The
  provider logs one `warn!` per handle that lists these pointers (a new `NativeNotice` kind,
  logged once per handle like the other notices). **Ruling for Sven to confirm** (R2.10,
  question 5).
- When all branches are removed, give the error `anyOf`.
- An `anyOf` with an `Any` branch and no other value keyword on the node accepts any value. Give
  the error `schema` (R2.5).
- A branch that is itself only an `anyOf` stays as it is. The API accepts it (case 33).
- Distribution copies the properties of `P` into each branch. The optional and union-typed
  properties of `P` are then in the schema once for each branch. It is not known whether the API
  counts these limits for each branch or for the whole schema. Probe case 56 shows that it counts
  each copy (R2.5.1). The
  transform does not distribute when the node has no value keyword other than annotations.

The case-08 test uses the **open** schemars shape, not case 08 as written. schemars removes
`additionalProperties: false` from the flattened parts (`AllowUnknownProperties`). Input: a typed
parent `{id}`, required `id`, no `additionalProperties`, beside `anyOf` of open branches
`{type: const "A", x}` and `{type: const "B", y}`. Output: probe case 18. Case 08 as written (a
closed parent and a closed branch) gives the error `anyOf` by design.

**Step 6. Annotations beside `anyOf`.** The API accepts `$schema`, `title`, `description` and
`default` beside `anyOf` (cases 15, 16, 17, 34). The transform keeps these on the `anyOf` node. It
does not move them into the branches. Other annotations beside `anyOf` (`examples`, `deprecated`,
`readOnly`, `writeOnly`) are not proven; the transform removes them from the `anyOf` node. These
keywords do not change the accepted values.

**Step 7. Add `type: "object"`.** Give `type: "object"` to each node with `properties`, `required`
or `additionalProperties` and no `type` (difference 4 of R2.3). A node whose type set has no
`"object"` keeps its type, and its object keywords are removed (they do not apply).

**Step 8. Close every object and check `required`.**

- Set `additionalProperties: false` on each object node that has none (difference 3 of R2.3). This
  includes `{"type": "object"}` with no `properties` (probe cases 29 and 30). When a node of this
  kind has no `properties` key, the provider logs one `warn!` per handle (a hand-written
  `{"type": "object"}` for free-form data then accepts only `{}`).
- Then check `required` on each object node. A required name that `properties` does not declare
  makes the object type unsatisfiable. Remove `object` from the type set. If the type set is then
  empty, the node is `Never`. A `Never` node in an `anyOf` branch is removed (step 5 rules). In
  other places, give the error `required`, because the subset has no schema for "any value" and no
  form for "no value".

**Step 9. Check the result.** Serialize the node to `Value`. Walk S' and check property 1 of R2.3.
Walk the root and each kept root entry one time. Do not follow a kept `$ref`; check instead that
it is plain, that it points to a kept entry, that it is not inside an `allOf`, and that the root is
`type: "object"`. A failed check is a bug in the transform. Return the error `internal` with the
pointer into S'. Do not send the request.

### R2.5 The early error

The list is exhaustive for the current design. A builder adds a keyword only with a probe result.

| Keyword | Construct | Remedy in the error text |
| --- | --- | --- |
| `additionalProperties` | A schema value (a map with a string key, for example `HashMap<String, V>`) or `true` (cases 09, 12) | Use `Vec<Entry>` with a key field |
| `patternProperties` | Any value (case 10); schemars emits it for a map with an integer key | Use `Vec<Entry>` with a key field |
| `propertyNames` | Any value (section 2.4) | Use `Vec<Entry>` |
| `unevaluatedProperties` | A value other than `false` (case 35 rejects the keyword); `false` that step 9 still finds (R2.4) | Use a struct |
| `const` / `enum` | An object or array value (case 11) | Use a scalar tag |
| `$ref` | Recursive, not local, does not resolve; also `$anchor`, `$dynamicRef`, `$recursiveRef`, a non-root `$id` | Use a non-recursive type |
| `size` | The runaway guard (100 000 created nodes) stops the transform (pointer `#`); or the input nests JSON deeper than 128, the step 0 walk is deeper than 256, or the steps go above the stack budget (R2.4, depth bound; pointer at the node) | Make the output type smaller |
| `prefixItems`, `items` as an array, `additionalItems`, `unevaluatedItems` | Any value (tuples). `[T; N]` is not an error (see below) | Use a struct or `Vec<T>` |
| `contains`, `minContains`, `maxContains` | Any value | Remove the constraint |
| `dependentRequired`, `dependentSchemas`, `dependencies` | Any value (case 23 rejects `dependentRequired`) | Remove the constraint |
| `minProperties`, `maxProperties` | Any value (case 22) | Remove the constraint |
| `then` / `else` | A subtree with an object keyword (removing it would forbid a property) | Remove the condition |
| `schema` | An `Any` node (R2.4 step 1) at the root, as a property value, as `items`, or in an `anyOf` with no flattened parent | Use a typed field in place of `serde_json::Value` |
| `schema` | A `Never` node at the root, as `items`, or as a required property | Remove the field |
| `required` | Step 8 makes an object node unsatisfiable outside a branch | Declare the property |
| `allOf` / `anyOf` | A merge conflict that the table cannot express, or all branches removed | Simplify the composition |
| `internal` | Step 9 found a node outside the subset | Report a bug |
| `schema` | A value that is not a schema (not an object and not a boolean) at a schema position | Remove the field. |
| `schema` | An empty `allOf`, `anyOf` or `oneOf`, or one whose value is not an array (step 0) | Simplify the composition. |
| `schema` | Step 0 finds a `properties`, `required` or `type` value of the wrong JSON type | Remove the field. |
| `unevaluatedProperties` | The flag `unevaluatedProperties: false` beside an input `anyOf` with two or more schema branches (a renamed `oneOf` is distributed with it) | Use a struct. |
| `anyOf` | All branches were removed (each branch accepts no value) | Simplify the composition |

`Any` as an `allOf` member or as a flattened `anyOf` branch is the identity, not an error.

The error text starts with a fixed prefix, for example
`the output schema has no form that native structured output accepts:`, followed by the keyword,
the pointer and the remedy. A test pins the prefix. The `# Errors` docs of both crates name the
error.

Not an error: `[T; N]`. schemars 1.2.3 emits `items` plus `minItems` and `maxItems` for it, not
`prefixItems`. The transform keeps `items` and removes `maxItems` and `minItems` above 1, so the
length is not enforced (difference 1 of R2.3). A tuple still gives the error.

Not an error: a map with a unit-enum key. schemars emits a closed object with optional
`properties` for it, which the transform keeps.

Unknown keywords (not in the list, not handled by a step) pass through unchanged, and the API
decides. This is a denylist, as today (R2.10, question 2).

#### R2.5.1 API grammar limits

The probes found four limits of the API. Each one gives HTTP 400 `invalid_request_error`:

| Limit | Evidence | API text (shortened) |
| --- | --- | --- |
| 16 properties with a union type (`anyOf` or a `type` array, also `Option<T>`) | Cases 26, 48, 49 | `too many parameters with union types (30 ...) (limit: 16 parameters with unions)` |
| 24 optional properties | Case 47 | `too many optional parameters (40) ... (limit: 24)` |
| Grammar size | Cases 25 (40 closed branches), 53 (about 2 000 nodes), 54 | `The compiled grammar is too large ...` |
| 10 000 subschemas | Case 55 | `Schema exceeds the maximum of 10000 subschemas.` |

The limits count over the whole schema, also in nested objects: in case 26, one union property in a
struct used at 30 places counted 30 times.

**Decision (Sven, 2026-12-11): the transform does not count or pre-check these limits.** The API's
own 400 message is clear, and the API can change the limits. Rule B does not classify these
messages, so they arrive as `ModelError::Rejected`, as on `main`.

**The transform must not multiply them without need.** Two steps can multiply them:

- Inlining copies each property of a definition at each use. Ruling 6 keeps plain refs where the
  API accepts them. Probe cases 57 and 58 show that the API counts a kept definition one time, not at
  each `$ref`.
- Distribution (step 5) copies the properties of a flattened parent into each branch. Probe case 56
  shows that the API counts them for each branch. A flattened struct with many optional fields and
  several variants can therefore fail on the native path and work on the forced path. There is no exact form with fewer copies, so the API's
  400 is then the result.

The README states the four limits and these two multiplications.

### R2.6 Path choice for a schema with no closed form

The transform runs only on the native path. A handle on the `ForcedTool` path does not run it. On
that path, a map or a recursive type still works, as on `main`.

A handle is on the native path only in three cases: rule A, `ExtendedThinking::Enabled` (on
Bedrock, any thinking mode), or a learned rule B. In each case the API is known to reject a forced
`tool_choice`. A fall back to `ForcedTool` would thus send a request that the API rejects. It would
replace a clear local error with a less clear HTTP 400.

**Recommendation: no fall back to `ForcedTool`. Give the early error.** Sven must confirm it
(R2.10, question 3).

Rule B interaction:

- On a handle that is on the forced path, the forced request is sent first, as today. The native
  body is built only for the fallback (Anthropic: at once, as a `Result`; Bedrock: in the `rebuild`
  closure). The schema error is part of that `Result`.
- When the forced request gets the classified rejection, the handle learns. The fallback then
  yields the schema error as the stream error. It sends no second request. This is the existing
  rule "a native build error is yielded only on fallback" (section 7.4).
- After that, each `invoke` on the handle fails before the stream starts, because `build_body`
  returns the error.

**Cost on forced handles (Anthropic).** `invoke` builds the native body for every forced request
(`model.rs`), so the full transform runs on handles that never learn. Keep a one-entry cache per
handle: the hash of the input schema bytes and the transform result. The builder can build the
native body lazily, as Bedrock does, in its place. This is the builder's call.

### R2.7 Signature and error type

```rust
pub(crate) fn native_output_schema(schema: &Value) -> Result<NativeSchema, UnsupportedSchema>;

pub(crate) struct NativeSchema {
    pub(crate) schema: Value,
    pub(crate) removed_branches: Vec<String>, // input pointers, for the warn! of R2.4 step 5
    pub(crate) closed_free_objects: Vec<String>, // input pointers, for the warn! of step 8
}

pub(crate) struct UnsupportedSchema {
    pub(crate) keyword: &'static str, // for example "additionalProperties"
    pub(crate) pointer: String,       // RFC 6901 into the input; "" is written as "#"
    pub(crate) remedy: &'static str,  // R2.5
}
```

`UnsupportedSchema` implements `Display` and `std::error::Error`.

**Where the error is raised.** Anthropic: `plan_native` returns the error, and `build_body` maps it.
Bedrock: `json_schema_output_config` maps it. Both run before any HTTP request. The two `warn!`
lists go into the notices of the built body, so they are logged only when that body is sent
(section 7.4).

**Error type: `ModelError::Other(anyhow::Error::new(e))`.** All other local errors of `build_body`
(both crates) already use `ModelError::Other`. No core change is necessary, so `core` gets no bump
and section 7.8 stays true. `ModelError::Other` is `#[error(transparent)]`, so the message is the
only thing that a caller can match. `RetryingModel` does not retry `Other`.

A new `ModelError` variant was considered and not chosen. `ModelError` is `#[non_exhaustive]` and
already has field variants. Thus a new variant is not a breaking change: the "field variant on an
all-unit enum" rule does not apply, because no `as isize` cast of `ModelError` is possible today.
But a new variant is new core API that both provider crates use in the same PR. The CLAUDE.md rule
then requires a hand bump of `core`, of its `[workspace.dependencies]` pin and of the facade. This
is release risk with no gain for this fix. `UnsupportedSchema` stays `pub(crate)`. A public type is
a later additive change (R2.10, question 4).

### R2.8 Tests

**Unit tests (CI), in both copies.**

- Step 0: each direct error of R2.5 with its keyword and pointer; a non-root `$id`; `$anchor`; a
  ref to `#` (recursive through the root); a recursive type through two definitions; a shared
  definition used twice (no false cycle); an unreferenced `$defs` entry with a map (no error).
- Step 1: the removal and rename tests; `{"not": {}}` is `Never`; the `Any` forms (`true`, `{}`,
  `{"description": ...}`, `{"default": null}`); `oneOf` beside `anyOf` gives two sources.
- Step 2: a plain ref from a property, from `items` and from an `anyOf` branch is kept (the entry is
  transformed one time); a ref composition is inlined (the field `description` wins); a ref in
  `allOf` and a ref that a merge reaches are inlined; a nested pointer is inlined; a non-object root
  inlines every ref and has no `$defs`; an entry that only merges use is removed; a percent-encoded
  name and `~1`; `definitions`; a draft-07 input ignores keywords beside `$ref`.
- Step 3: one test for each row of the `M` table, and one test for each challenge item:
  (a) `number` ∩ `integer` is `integer`;
  (b) an object node merged with a leaf gives one node, not an `allOf`;
  (c) two array properties with object items merge their items; `minLength` / `maxLength` /
  `minItems` / `format`;
  (d) two `anyOf` sources stay apart until step 5;
  (e) a merge result with `anyOf` beside value keywords is distributed again (fixpoint);
  (f) `unevaluatedProperties: false` beside a flattened `anyOf` closes each merged branch, not the
  parent;
  (g) a required name that a closed side forbids removes only `object` from a type set with `null`;
  (h) a stand-alone `{"properties": {"a": ...}, "required": ["a", "b"]}` gives the error `required`.
- Cases 06 and 07 as written give the error `allOf`.
- Step 5: the open schemars shape of case 08 gives case 18; a product of two sources and its order;
  an `Any` branch is the identity; a removed `Never` branch is reported with its pointer; all
  branches removed gives `anyOf`.
- Steps 6 to 8: the annotation rule and the joined `description`; case 01 and case 13 get a type
  and a close; `{"type": "object"}` alone is closed and reported.
- R2.5: one test for each row, with the expected keyword, pointer and the fixed prefix.
- Step 9: a hand-made bad S' gives `internal`, also a `$ref` with a sibling, a `$ref` in `allOf`, a
  `$ref` to a missing entry, and `$defs` beside a root `anyOf`.
- `unevaluatedProperties`: the schemars output of `deny_unknown_fields` with a flattened enum is
  converted; a value other than `false` gives the error.
- Determinism: two runs give the same bytes.
- Copy sync: a script in the `fmt` job (for example `scripts/check-native-schema-sync.sh`) removes
  the `//!` lines of both copies and compares the rest. A cross-crate `include_str!` is not used,
  because it breaks `cargo publish`. All provider-specific text moves into `//!` lines.

**Invariant checks (CI).** A test helper walks S' and asserts property 1 of R2.3. Every unit test
and every schemars test calls it.

**Equivalence checks (CI).** `jsonschema` 0.64 is already a workspace dependency (used by
`paigasus-helikon-evals`). Add it to both provider crates as a dev-dependency with
`workspace = true`. It adds no new crate to `Cargo.lock`. For each test schema, validate sample
values against S and S' and compare the results. `jsonschema` resolves local refs, so S' with kept
`$defs` is validated as it is. The invariant helper checks each kept entry one time, with the step 9
rules for a kept `$ref`.

1. The sample set contains at least one valid value for each `anyOf` branch, and each optional
   property both present and absent. A wrong distribution or a wrong removal is then visible.
2. It also contains each valid value with one required property removed, a wrong tag, a wrong
   scalar type, and `null`. Values with an undeclared property, and non-object values at an
   untyped node, may differ only in the direction of R2.3 differences 3 and 4. The test asserts
   that direction.
3. For schemars types, the test also checks against the Rust type. It serializes Rust values
   (every variant, `Some` and `None`) and asserts that S' accepts each one. For each sample that S'
   accepts, it asserts that `serde_json::from_value::<T>` succeeds.

The workspace has no property-test crate (`proptest` and `quickcheck` are not in `Cargo.lock`). A
seeded generator in the test module is enough. A new dev-dependency is the builder's call and then
needs a `deny` check.

**The sandwich rule.** For a mutated sample (R2.8, item 2), the harness does not require equality
of S and S'. It requires `closed(relax(S)) ⊆ S' ⊆ relax(S)`, where `relax(S)` is S without the
removed limits and the oneOf exclusivity (differences 1 and 2), and `closed(...)` adds the closing
of differences 3 and 4. For a valid sample, S and S' must agree exactly (equality).

**Mutation check.** Before the PR, the builder runs the suite against deliberate wrong transforms
and records that each one fails: the intersection of `required` in place of the union, a dropped
branch, the wrong product order, no fixpoint, a plain type-set intersection, and `{}` as an error
in a flattened `Option<Enum>`.

**schemars types (CI), in both copies.** Derive the schema with `schemars` 1.x. Run the transform,
the invariant check and the equivalence checks:

- an internally tagged enum (unit, newtype-struct and struct variants);
- an adjacently tagged enum;
- an externally tagged enum (with unit variants), also flattened;
- an untagged enum, also flattened, and with a variant struct that has `deny_unknown_fields` (the
  removed branch and its pointer);
- a struct with `#[serde(flatten)]` of a struct, and of an internally tagged enum;
- two flattened enums in one struct (the product);
- `Option<flattened internally tagged enum>` and `Option<flattened untagged enum>`;
- `deny_unknown_fields` with a flattened enum (`unevaluatedProperties`);
- `Option<T>`, `Option<Struct>`, `Option<Enum>`, `Vec<T>`, `Vec<Option<T>>`, `Result<T, E>`;
- `NonZeroI32` (it uses `not`; the removal is a documented loss);
- a map with a unit-enum key (works);
- `rust_decimal::Decimal` only if the crate is already in `Cargo.lock`; else a hand-written schema
  with the same shape (`type: ["string", "number"]` with `pattern`);
- error cases: `HashMap<String, u32>` (`additionalProperties`), `HashMap<u32, u32>`
  (`patternProperties`), a recursive type such as `struct Node { children: Vec<Node> }` (`$ref`), a
  tuple (`prefixItems` or `items`), and a `serde_json::Value` field in four forms
  (plain, with a doc comment, with `#[serde(default)]`, and as `Vec<Value>`) (`schema`).

**Integration tests (CI).**

- Anthropic, `wiremock`: a native handle with a `HashMap` output schema. `invoke` returns the
  error, and the mock server receives **zero** requests. This is the early-error test; it needs no
  API key.
- Anthropic, `wiremock`: a rule B handle with the same schema. One forced request, the rejection,
  then the schema error as a stream error, and no second request.
- Bedrock, `fallback.rs` fakes: a `rebuild` that returns the schema error yields it after
  `record_rejection()`, with no second send.

**Live tests (manual, `#[ignore]`).**

- The existing native live tests of both crates, including `live_internally_tagged_enum_native`
  (Anthropic, `src/live_round_trip.rs`) and `native_output_internally_tagged_enum` (Bedrock,
  `tests/live.rs`).
- New, on both crates: a struct with a flattened struct and a flattened internally tagged enum; an
  adjacently tagged and an externally tagged enum.
- New, on both crates: a corpus test that sends S' of every schemars type of the CI list (not the
  error cases) with `max_tokens: 2000`. It asserts HTTP 200, a `stop_reason` that is not
  `max_tokens`, and that S and S' accept the returned value. This is the only test of property 1
  against the real API.

**Probes.** Cases 15 to 55 ran on the direct API (R2.1). Cases 56 to 58 ran on the direct API, and
cases 15 to 58 ran on Bedrock on 2026-12-12. The results are in R2.1.

| Case | Question |
| --- | --- |
| 56 | A distributed flattened parent: 3 closed branches, each with the same 10 optional properties (30 copies, 10 names). A 400 means that the API counts the copies over the whole schema. |
| 57 | Case 26 with a kept definition: one definition with one union property, referenced by 30 properties. A 200 means that the API counts a kept definition one time. |
| 58 | The same with one optional property in the definition (30 references). |

### R2.9 Docs and release

- Both crate READMEs (`crates/paigasus-helikon-providers-anthropic/README.md`,
  `crates/paigasus-helikon-providers-bedrock/README.md`): replace the "keep open" text with the
  closed-schema rules. Add a table of the types that work and the types that give the error: a map
  with a string key or an integer key fails, a map with a unit-enum key works, recursive types,
  `serde_json::Value`, tuples. State the four differences of R2.3, that the error comes before the
  request, and that the same types still work on the forced path. State the API grammar limits of
  R2.5.1 (16 union-typed properties, 24 optional properties, grammar size, 10 000 subschemas), that
  `Option<T>` counts as a union, and that a flattened enum copies the parent fields into each
  variant.
- `docs/book/src/concepts/model-providers.md`: the Anthropic and the Bedrock native paragraphs get
  the same facts in short form.
- `docs/book/src/concepts/structured-output-builder.md`: check the sentence of section 8 again
  against the new rules.
- The `# Errors` docs of both crates (`src/lib.rs`) name the early error and its prefix.
- The module doc of both `translate/native_schema.rs` files: replace the rule list with the steps
  of R2.4 and the error list of R2.5. All provider-specific text is in `//!` lines (copy sync).
- Section 7.6 of this spec stays as history. This revision supersedes it. Section 4 ("Changes to
  the Bedrock provider" as a non-goal) is also superseded.
- **Release.** The Bedrock copy changes in this PR, so release-plz bumps the Bedrock crate and the
  facade too. No version is bumped by hand. release-plz copies the squashed PR title into the
  changelog of each changed crate, so the PR title names both providers, for example
  `fix(providers): SMA-848 use native structured output on anthropic and close native output
  schemas on anthropic and bedrock`.

### R2.10 Open questions and rulings for the owner

1. **Differences 3 and 4 of R2.3.** The API requires a closed, typed object node. Thus a value with
   an undeclared property, or a non-object value at an untyped node, is rejected by S' and accepted
   by S. For a schemars-derived struct, serde ignores unknown fields, so no value that deserializes
   into the output type is lost. This argument is true only for schemars-derived structs. A
   hand-written `{"type": "object"}` for free-form data becomes an object that accepts only `{}`.
   This is a silent loss of data where `main` gives an HTTP 400; step 8 logs a `warn!` for it.
   Recommendation: accept both differences.
2. **Denylist or allowlist.** R2.5 is a denylist: an unknown keyword passes through, and the API
   decides. Recommendation: the denylist.
3. **No fall back to `ForcedTool`** (R2.6). Recommendation: confirm.
4. **Error type** (R2.7): `ModelError::Other` with a crate-private `UnsupportedSchema`, no core
   change.
5. **Removed unsatisfiable branches** (R2.4 step 5): removed, with one `warn!` per handle that
   lists the pointer of each removed branch. The alternative is an error.
6. **Kept `$defs` (Sven's decision, 2026-12-11; it supersedes the earlier full-inlining ruling).**
   The transform keeps root definitions and plain refs where the probes prove the API accepts them,
   and inlines only where the API needs it (R2.4 step 2). Reason: inlining multiplies the
   properties that the API's limits count (case 26, R2.5.1). Cases 57 and 58 measure the gain.
7. **Recursive types.** Every recursive `$ref` gives the early error, also a cycle of plain refs
   that step 2 would keep. Section 2.4 proves that the API rejects a recursive `$ref`, so no probe
   is necessary. This is final for this PR; a bounded unroll is not planned. Sven must confirm this
   adjustment: his instruction allowed a plain-ref cycle to pass through when the rejection was not
   proven.
8. **Runaway guard of 100 000 created nodes**, in place of a size budget. The API's limits decide
   the rest (R2.4, R2.5.1).
9. **No pre-check of the API grammar limits** (Sven's decision, R2.5.1).
10. **`unevaluatedProperties: false` is converted** to `additionalProperties: false` where it is
    exact; else the error (R2.4).
11. **Annotations beside `anyOf`** (`$schema`, `title`, `description`, `default`) are kept on the
    node; other annotations there are removed (R2.4 step 6).

12. **Known limit: an early error that is not needed.** A property schema that a later merge would
    narrow can still give an early error, although the merged result has a closed form. This is
    rare. It is accepted for this PR. The CodeRabbit review of 2026-12-12 found more shapes of
    the same kind. Each one gives an error, never a wrong schema, and each one is accepted for this
    PR:
    - an `Any` property of an object that step 8 removes because a required property accepts no
      value (the property gives `schema`, although `null` is left);
    - a `$ref` target or an `allOf` member whose own `anyOf` loses every branch (it gives `anyOf`
      in its own position, although the inline form in a branch is removed);
    - a kept `$defs` entry whose only use is in a branch or an optional property that step 8
      removes (the entry still gets the entry rules, and a valid one stays in `$defs`);
    - two different `pattern` values merged before a later `allOf` member removes `string` (the
      result depends on the member order).
13. **Resolved: stack depth of steps 1 to 9.** Before the fix, step 0 stopped a walk deeper than
    256, but the later steps used more stack for each level. Measured in a debug build on a 2 MiB
    thread: 77 links of `$ref` beside `description`, 53 links of a property `$ref` beside
    `description`, about 170 inline levels, a merge of two objects 91 levels deep, or 85 levels
    of a flattened `anyOf` overflowed the stack. `parse` alone overflowed at 243 levels. Step 0
    also skipped a finished target, so a chain of aliases that earlier properties finished passed
    step 0 at any length, and step 2 then inlined it with one recursion for each alias (a review
    finding). A `then` with a long `$ref` chain and a deep `default` value overflowed too.
    The fix is the depth bound of R2.4: a JSON depth of 128, a walk depth of 256 that counts
    finished targets again, a stack budget of 1 MiB for steps 1 to 8, and a loop for the alias
    chains of step 2 and for the search in `then` and `else`. A lower step 0 bound alone was not
    chosen, because it would reject the 40-level shared-definition test schema. A transform thread
    with a larger stack was not chosen, because the bounds work without a thread, a spawn per
    request, or a dependency on the async runtime.

**Controller rulings during the implementation** (they changed the text above):

- An optional `Never` property is removed from `properties`, with no error.
- A required `Never` property removes the distributed branch, or removes `object` from a
  multi-type set.
- An `Any` branch of a step-5 source is the identity branch (R2.4 step 5).
- An array node is not a leaf. A merge of `items` is recursive (R2.4 step 3).

**Alternative considered and not chosen: an unforced synthesized tool.** Probe 2.2 shows that
Sonnet 5.5 calls the synthesized tool when no `tool_choice` forces it. A tool `input_schema`
accepts maps and recursion, and the repair turn covers a text answer. Sven decided on the early
error (decision 2), so this alternative is not used. Sven can reopen it.

**Alternative B, not chosen: let the API merge `allOf`.** Cases 50 and 51 show that the API
accepts `anyOf` of `allOf`. Steps 3 and 5 could then be "inline `$ref`, wrap, close". But the API
merges as a union of structs (case 51 returned a value that JSON Schema rejects), so S' would not
accept the same values as S, and the `jsonschema` test could not model them.

### R2.11 Spec challenge of Revision 2 (2026-12-11) — what changed

The critique is the final output of the `spec-challenger` run of 2026-12-11. Sven triaged every
finding. All were accepted:

- **BLOCKER:** S has JSON Schema semantics (R2.3). The case-08 test uses the open schemars shape;
  cases 06 and 07 as written give the `allOf` error by design (R2.4 step 5, R2.3). The R2.2
  sentence and the property-1 citation of case 07 are corrected.
- **Merge gaps (a) to (h):** the `M` table, the fixpoint of steps 3 and 5, the
  `unevaluatedProperties` order, type sets with `integer` / `number`, the `required` check in step
  8, and one unit test for each item (R2.4, R2.8).
- **"Any value" by meaning:** the `Any` and `Never` marks, `{"not": {}}` as `false` before step 1,
  and `Any` as the identity in step 5 (R2.4 step 1, R2.5).
- **Removed branches:** one `warn!` per handle with the pointers (ruling 5).
- **Test gaps (1) to (6):** branch and optional coverage, checks against the Rust type, a live
  corpus test, a mutation check, more schemars shapes, and CI tests for the early error and the
  Bedrock `rebuild` (R2.8).
- **Probe evidence:** the case files and runners are committed; the runners record the body, the
  `stop_reason` and, on the direct API, the request ID (R2.1).
- **MINOR findings:** annotation order, pointers, step order with `$id`, draft semantics, subschema
  positions, `oneOf` beside `anyOf`, an incremental size budget with the keyword `size`, the cost
  on forced handles, determinism, the map wording, the copy-sync script in the `fmt` job, the
  premise of differences 3 and 4, `then` / `else`, the error text and remedies, and a PR title that
  names both providers.
- **QUESTIONS:** the unforced synthesized tool and alternative B are recorded as not chosen. The
  recursion error is final. Full inlining is ruling 6. The other questions became probe cases 37 to
  55.

**Probe results of cases 15 to 55 (folded in on 2026-12-11).** R2.1 has the table. Folded in:
annotations beside `anyOf` are kept (step 6); non-object roots, the `Decimal` shape and complex
`default` / `examples` work with no special rule; `minProperties`, `maxProperties`,
`dependentRequired` and `unevaluatedProperties` are in the error list, and
`unevaluatedProperties: false` is converted where exact; the API grammar limits are documented and
not pre-checked (R2.5.1); the size budget became a runaway guard of 100 000 nodes; Sven's ruling 6
keeps root `$defs` and plain refs where proven; every recursive `$ref` gives the error (ruling 7);
probe cases 56 to 58 (`cases4.jsonl`) test how the API counts distributed and kept properties.

**Note (2026-12-12): Bedrock probes done.** Bedrock ran cases 15 to 58 and gave the same verdict as
the direct API for every case, with matching error messages. The grammar limits (16 union-typed
properties, 24 optional properties, grammar size, 10 000 subschemas) hold on Bedrock, which returns
them as a `ValidationException`. The text "direct API only" and "Bedrock was not run" in R2.1
is superseded. The Bedrock README and the book state the same.
