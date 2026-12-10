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
