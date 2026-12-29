# paigasus-helikon-providers-bedrock

The Amazon Bedrock **Converse API** model provider for the [Paigasus Helikon](https://github.com/SMK1085/paigasus-helikon) AI SDK — a Rust SDK for building AI agents. `BedrockModel` implements [`paigasus-helikon-core`](https://crates.io/crates/paigasus-helikon-core)'s `Model` trait against the Bedrock Converse streaming API, with support for tool use, streaming, structured output (forced-tool synthesis, or native output on Claude Sonnet 5.5 and Opus 5.5), and a tool-input schema rewriter that makes serde/schemars schemas acceptable to Bedrock's validator.

> **Disambiguation:** this crate is the **Converse model provider** — it lets you invoke Bedrock-hosted LLMs as a drop-in `Model`. It is distinct from [`paigasus-helikon-runtime-agentcore`](https://crates.io/crates/paigasus-helikon-runtime-agentcore), which is the **Bedrock AgentCore runtime** host.

## Install

```bash
cargo add paigasus-helikon-providers-bedrock
```

Most users enable the `bedrock` feature on the [`paigasus-helikon`](https://crates.io/crates/paigasus-helikon) facade instead, which re-exports this crate as `paigasus_helikon::bedrock`.

```bash
cargo add paigasus-helikon --features bedrock
```

## Example

```ignore
use paigasus_helikon_providers_bedrock::BedrockModel;

// Loads AWS credentials and region from the standard credential chain
// (environment variables, ~/.aws/config, SSO, IMDS, …).
//
// The credential chain is lazy — auth failures surface at invoke() time,
// not during construction.
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = BedrockModel::from_env("global.anthropic.claude-sonnet-5-5").await?;

    // Pass `model` to LlmAgent::builder::<()>().model(model).
    // Everything downstream is provider-agnostic.
    Ok(())
}
```

The example uses a cross-region inference profile id (`global.`). In `us-east-1`, current Claude models on Bedrock need an inference profile id in place of a bare `anthropic.` id. Claude 3.x models are not supported.

For explicit client construction (useful in tests or when you already have an `aws_config::SdkConfig`):

```ignore
use aws_config::BehaviorVersion;
use paigasus_helikon_providers_bedrock::BedrockModel;

async fn build_model() -> Result<BedrockModel, paigasus_helikon_providers_bedrock::BuildError> {
    let sdk_cfg = aws_config::defaults(BehaviorVersion::v2026_12_14())
        .region(aws_config::Region::new("us-east-1"))
        .load()
        .await;

    BedrockModel::converse("amazon.nova-pro-v1:0")
        .sdk_config(&sdk_cfg)
        .build()
}
```

## Model families

The crate detects the model family from the Bedrock model ID and routes capability flags accordingly:

| Family | Examples | Structured output | Forced tool choice |
| --- | --- | --- | --- |
| `Anthropic` | `anthropic.claude-*`, `us.anthropic.*`, `global.anthropic.*` | yes (forced-tool synthesis; native output on Sonnet 5.5 and Opus 5.5, and on any Claude model with thinking on) | yes, except Sonnet 5.5 and Opus 5.5, and except any Claude handle with thinking on (it uses the native path from the first request) |
| `AmazonNova` | `amazon.nova-*` | yes (forced-tool synthesis) | yes |
| `Mistral` | `mistral.mistral-*` | yes (forced-tool synthesis) | yes |
| `AmazonTitan` | `amazon.titan-*` | no (degrades to text) | no |
| `Llama` | `meta.llama*` | no (degrades to text) | no |
| `Cohere` | `cohere.command-*` | no (degrades to text) | no |
| `Unknown` | anything unrecognized (use `BedrockModelBuilder::family` for an opaque ID) | no | no |

Detection reads the first segment of the model ID. If the first segment is not a provider name, detection reads the second segment. This skips a geographic prefix. The known prefixes are `us.`, `eu.`, `apac.`, `jp.`, `au.`, `ca.`, `in.` and `global.`. A future prefix works too. For an ARN, detection uses the resource ID, which is the text after the last `/`. An opaque ARN, such as an application inference profile ARN, gives `Unknown`.

### Opaque model IDs

Some model IDs do not name the model. Examples are application inference profile ARNs, provisioned-throughput ARNs and custom-model ARNs. Detection gives `Unknown` for these IDs. Use `BedrockModelBuilder::family` to set the family yourself.

```rust,ignore
use paigasus_helikon_providers_bedrock::{BedrockModel, ModelFamily};

let model = BedrockModel::converse(arn)
    .sdk_config(&sdk_cfg)
    .family(ModelFamily::Anthropic)
    .build()?;
```

The override has the full effect of a detected family. It sets the default capabilities and the request translation. It also controls how the provider sends `ToolChoice`, and which requests fail locally. These local failures apply to `ResponseFormat::JsonSchema` or `JsonObject` with `ToolChoice::Tool` or `ToolChoice::None`. They also apply to `ToolChoice::Tool` with an undefined name. `ToolChoice::Required` fails locally when the request has no tools and no `JsonSchema` or `JsonObject` format. Each of these formats adds a synthesized tool. The `from_env` constructor cannot take the override. Use the builder.

The `.capabilities(...)` method changes only the flags that `capabilities()` reports. It does not change the request. The `.capabilities(...)` value wins over the defaults of the family.

Set the family of the model that the profile uses.

The static rule for Claude Sonnet 5.5 and Opus 5.5 reads the model ID. An opaque ARN does not contain the model name, so the rule does not apply. A profile on one of these models works as follows. The first structured-output request sends a forced tool choice. Bedrock rejects it once. After one rejection, the handle uses native output. On the native path, the provider omits `ToolChoice::Required` and `ToolChoice::Tool` and logs a warning.

A request that fails locally does not change the handle. If several first requests run at the same time on one handle, Bedrock rejects each of them. A new handle sends the rejected request again. Build one handle and clone it. This recovery is not verified live for application inference profiles.

In a live test, Nova Pro, Lite and Micro (Nova 1) returned a tool name without its leading underscores. The provider maps such a name back to the declared name. The provider applies the same map to Nova Premier. Nova Premier is not tested. Two tool names that are equal without their leading underscores, for example `x` and `_x`, fail at request build.

In a live test, these models returned the argument `_id` as `id`. The provider also maps top-level argument names back. This applies to structured output too. In a probe, nested names in an object and in array items kept their underscores. The provider does not restore a key that the top-level `properties` do not declare. When `_id` is declared, a returned extra key `id` is renamed to `_id`.

A call to a tool with such an argument arrives as one delta at the end of its block. Structured output with such an argument also arrives as one delta at the end of its block. Two top-level argument names that are equal without their leading underscores fail at request build. This check applies to the tool schemas that the request sends, including the structured-output schema. For example, a request with `ToolChoice::None` sends no tools on Nova, so it does not check them.

The map-back for tool names reads the model ID. An opaque ARN does not contain the model name, so the map-back does not apply. This includes an application inference profile, provisioned throughput and a custom Nova model. On such a profile, do not start a tool name or a top-level argument name with `_`. The Nova prompt router is not covered.

## Structured output and the schema rewriter

For families that support forced-tool-choice (`Anthropic`, `AmazonNova`, `Mistral`), structured output (`ResponseFormat::JsonSchema`) is synthesized as a hidden tool call — the model is forced to call a reserved internal tool whose input schema is the user-supplied JSON Schema. The tool is named `paigasus_structured_output`. The provider rejects a user tool with this name, or with the legacy name `__paigasus_structured_output__`, when it sends the tools. Claude Sonnet 5.5 and Opus 5.5 reject a forced tool choice. These models use native output instead (see the next section).

For tool input schemas, Bedrock's Converse validator rejects JSON Schemas that use `$ref`/`$defs`, `oneOf`/`anyOf`/`allOf`, or certain other keywords (such as `$schema`, `format`, `examples`). The `rewrite_tool_schema` function (exposed publicly for testing and advanced use) rewrites schemas inline: inlining `$ref` references, collapsing combinators into a flat object, and stripping unsupported keywords — so schemars-generated schemas for tagged enums and generic structs pass validation.

### Native structured output (Claude Sonnet 5.5 and Opus 5.5)

These models reject a forced `toolChoice`. For these models, the crate puts the `JsonSchema` in `outputConfig.textFormat`. The native output schema accepts `$ref`/`$defs` and `anyOf`.

On a finalizing turn after a tool round, the provider adds a hidden anchor tool, because Bedrock needs a tool configuration for that history. For `JsonSchema`, the request also sends `tool_choice: none` in `additionalModelRequestFields`, so the model must not call the anchor. If the model calls a tool in spite of this, the turn ends with `FinishReason::MalformedOutput`, and the stream gives no text from that call. On a finalizing turn, an agent loop then sends one repair turn. If the model calls a tool on the repair turn, the run fails. On a turn that is not a finalizing turn, the run fails. For `JsonObject`, the anchor has no tool choice, and its text is not constrained.

An Anthropic model ID that is not on the list can also reject the forced choice. This costs one rejected request for each `BedrockModel` handle. After that, the handle and its clones use native output. The crate logs one warning. Only a `ValidationException` with one of the two known rejection texts changes the handle. The request must also send a forced choice. Other errors go to the caller and do not change the handle. A request that fails locally does not reach Bedrock, so it cannot change the handle. For example, `JsonSchema` together with `ToolChoice::Tool` fails locally on a forced-choice handle.

The API rejects an open object. The crate thus rewrites the schema into a closed schema. The closed schema accepts the same values as the input schema, except for the four differences below. It makes these changes:

- It closes every object with `additionalProperties: false`, and gives each object node `type: "object"`.
- It merges `allOf` into one node. It copies the fields of a flattened parent into each variant of a flattened enum.
- It keeps a plain `$ref` to a root definition (`$defs` or `definitions`) when the root is an object. It inlines every other `$ref`.
- It changes `oneOf` to `anyOf`.
- It removes the keywords that the API does not accept. These are `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `multipleOf`, `maxItems`, `uniqueItems`, `minItems` above 1, `not`, `if`, `then` and `else`.

The closed schema differs from the input schema in four ways:

1. The removed limits are not enforced. The length of `[T; N]` is one such limit.
2. When two `oneOf` branches overlap, a value that matches both is accepted.
3. A value with a property that the schema does not declare is rejected. The API requires this.
4. A node with object keywords and no `type` accepts only an object. The API requires this.

The API does not enforce every constraint of the schema. The agent loop does not evaluate the JSON schema. It checks only that the result deserializes into the output type. Add your own validation for a limit that only the schema states. If your code needs exactly one `oneOf` branch to match, validate the result against the original schema.

These output types work on the native path:

| Output type | Native path |
| --- | --- |
| Struct, `Option<T>`, `Vec<T>`, enums (all four serde tags), `#[serde(flatten)]` | Works |
| Map with a unit-enum key | Works |
| `[T; N]` | Works; the length is not enforced |
| `HashMap<String, V>`, `HashMap<u32, V>` | Early error |
| Recursive type | Early error |
| `serde_json::Value` | Early error |
| Tuple | Early error |

A schema that has no closed form gives an early error. The error comes before any request. It is a `ModelError::Other`, and its message starts with `the output schema has no form that native structured output accepts:`. The message then names the keyword, the pointer into the schema and a remedy. The remedy tells you to use another type, for example `Vec<Entry>` with a key field in place of a map. The same types still work on the forced path. A `HashMap` with an integer key gives the keyword `patternProperties`. A tuple gives the keyword `prefixItems` or `items`. A `serde_json::Value` field gives the keyword `schema`. A schema that nests too deeply also gives an early error. The keyword is `size`, and the pointer shows where the limit applies. The limit depends on the shape. A debug build accepts about 21 levels of documented struct fields, about 16 levels in a tagged-enum variant, and JSON nesting up to 128. Make the output type less deeply nested.

The crate logs two notices with `warn!`, each one time for each handle. The first notice says that the rewrite removed branches that accept no value. The second says that the rewrite closed an object that declares no properties, so it accepts only `{}`. Both notices list the pointers into the input schema.

Bedrock has grammar limits. It counts them over the whole schema. The limits below were probed on the direct Anthropic API on 2026-12-11 and on Bedrock on 2026-12-12. Both gave the same verdicts. Bedrock returns a `ValidationException` when a request goes over a limit. The text of that error is from Bedrock. The crate does not check the limits.

- 16 properties with a union type. `Option<T>` is a union.
- 24 optional properties.
- The size of the compiled grammar.
- 10 000 subschemas.

A flattened enum copies the fields of the parent into each variant. The crate also inlines a struct at each use when its reference has an annotation beside it. A field with a doc comment is one such case. Each copy counts toward the limits.

One limit comes from serde, not from the crate. serde does not support `deny_unknown_fields` together with `flatten`, so a schema for that combination is not reliable.

On this path, `JsonObject` degrades to text. User tools stay callable when `JsonSchema` is set. The crate omits `ToolChoice::Required` and `ToolChoice::Tool` with a warning. `ToolChoice::Tool` with a name that is not a defined tool is still an error. `ToolChoice::Required` with no tools and no response format is still an error. With a structured response format, the crate omits it with a warning.

When a model's family does not support forced-tool-choice, a `JsonSchema` response format degrades silently to a text response; no error is returned.

The stream delivers the reasoning text of a model as `ModelEvent::ReasoningDelta` whenever the model returns reasoning text, whatever the setting. AWS documents adaptive thinking by default on Claude 5 models. The setting `extended_thinking` is for two other uses: to request reasoning, and to send the stored blocks back (replay). It is not needed to receive deltas. See [Reasoning (Claude)](#reasoning-claude).

### `ToolChoice::None` after a tool round

A request can set `ToolChoice::None` when the history has tool calls. Bedrock needs a tool configuration for such a history. For Claude models, the provider sends tool specs for the tools that the history uses. A typed tool goes to `additionalModelRequestFields.tools` and gets no derived spec (see [Provider tool types](#provider-tool-types)). The provider also sends the Anthropic field `tool_choice: none` in `additionalModelRequestFields`. For other model families, the provider sends the tool history as text and sends no tool configuration. If the model calls a tool, the stream gives an error.

On families other than Claude, the model can write text that looks like a tool call, for example `[tool call ...]`. This is text, not a tool call. On Claude, a prompt that asks for a tool call can get an empty answer.

If you set `JsonSchema` or `JsonObject` with `ToolChoice::None`, the result depends on the model. On the native path (Claude Sonnet 5.5 and Opus 5.5), the provider keeps the hidden anchor tool. For `JsonSchema` it also sends `tool_choice: none` (see above). For other Claude models, Mistral and Nova, the provider gives a conflict error. For Llama, Titan, Cohere and unknown models, the provider gives no error. It uses the `ToolChoice::None` handling above and sends no structured output, so the response is text.

### Provider tool types

A tool can declare a provider tool type for the `anthropic` provider. For Claude models, the provider sends a typed entry for such a tool. The typed entry replaces the generic tool spec. It has no description and no input schema.

Only `memory_*` types use the typed entry. The provider sends `{"type": "memory_20250818", "name": "<tool name>"}`, with the extra fields from `with_params`. It removes `cache_control`. Only the first `anthropic` declaration of a tool counts. If it is not a `memory_*` type, the tool gets the generic schema. Other families also get the generic schema.

With the typed memory tool and a `JsonSchema` response format, a Claude model on the native output path (for example Claude Sonnet 5.5) can write a note to its memory directory before it answers. The turn then ends with `FinishReason::ToolCalls` and has no JSON answer. This is model behavior. An agent loop runs the call and sends the next turn. The model can call a tool again before it answers. If you call `Model::invoke` directly, check the finish reason of each turn. On `FinishReason::Length`, `FinishReason::ContentFilter` or `FinishReason::MalformedOutput`, or if the stream has no `Finish` event, run no tool call and do not use the text as the answer. For the other finish reasons, if the turn has a tool call, run each tool call and send the next turn. If a turn with `FinishReason::Stop` has no tool call, the text is the answer. Treat any other turn with no tool call as an error.

Set `native_tool_types(false)` to send the generic schema for every tool:

```rust,ignore
// `sdk_cfg` is an `aws_config::SdkConfig`. See the explicit client example above.
let model = BedrockModel::converse("us.anthropic.claude-sonnet-4-6")
    .sdk_config(&sdk_cfg)
    .native_tool_types(false)
    .build()?;
```

Without a tool round in the history, the provider sends the typed entries in `additionalModelRequestFields`. It adds no placeholder.

Bedrock needs a `toolConfig` with at least one tool when the history holds a tool call or a tool result. If the request then has only typed tools, the provider adds a placeholder tool to `toolConfig.tools`. The placeholder has the reserved name `paigasus_structured_output`. Its description tells the model to never call it.

The model can call the placeholder in spite of its description, most likely with `ToolChoice::Required`. The turn then ends with `FinishReason::MalformedOutput`, and the stream gives no tool call for the placeholder. An agent run fails, and it does not run the other tool calls of that turn. To prevent the placeholder, set `native_tool_types(false)` or add at least one tool without a typed entry.

With typed tools, a forced structured-output request does not allow parallel tool calls in that turn. The provider sends `disable_parallel_tool_use: true` for that request.

## Reasoning (Claude)

AWS documents that, when the request has no `thinking` field, Claude 5 models (for example Sonnet 5.5) can think adaptively at their default effort. In the probe of 2026-11-29, Sonnet 5.5 with no `thinking` field did not think on a short task (3 of 3 tries).

With `ExtendedThinking::Disabled` (the default), the provider sends no `thinking` field and does not send reasoning blocks back. To keep reasoning between tool calls, set `extended_thinking` on the builder to `Adaptive` (with an effort) or `Enabled`. The provider then sends the thinking keys in `additionalModelRequestFields`. The stream keeps the blocks of a Claude handle in the session for all settings.

| Builder call | Key in `additionalModelRequestFields` |
| --- | --- |
| `extended_thinking(ExtendedThinking::Enabled { budget_tokens })` | `thinking: { type: "enabled", budget_tokens }` |
| `extended_thinking(ExtendedThinking::Adaptive)` | `thinking: { type: "adaptive", block_binding: { prefix_mismatch_behavior: "drop_block" } }` and the beta `thinking-binding-controls-2026-08-01` |
| `effort(Effort::Max)` | `output_config: { effort: "max" }` |
| `anthropic_beta("...")` | `anthropic_beta: [...]` |

`ExtendedThinking::Disabled` is the default. With `Disabled`, no effort and no beta flag, the provider sends none of these keys. Each call to `anthropic_beta` adds one flag, in call order. The provider sends a repeated flag once. If you set one of these three values on a model that is not in the Claude family, `build()` returns `BuildError::NotAnthropicFamily`. For an opaque ARN, call `.family(ModelFamily::Anthropic)` first. A setting other than `Disabled` also turns on the `reasoning` capability, unless you set the capabilities yourself.

```ignore
use paigasus_helikon_providers_bedrock::{BedrockModel, Effort, ExtendedThinking};

let model = BedrockModel::converse("us.anthropic.claude-sonnet-5-5")
    .sdk_config(&sdk_cfg)
    .extended_thinking(ExtendedThinking::Adaptive)
    .effort(Effort::Max)
    .build()?;
```

### Which model accepts which setting

The settings below were probed on 2026-11-29 in `us-east-1`. Other models were not probed.

- Claude Sonnet 5.5: `Adaptive` and `effort`. `Enabled` gives HTTP 400.
- Claude Sonnet 4.6 and Claude Opus 4.6: `Adaptive`.
- Claude Haiku 4.5: `Enabled`. Haiku 4.5 gives HTTP 400 for `effort`.

For another combination, the provider returns the API error unchanged. On Sonnet 5.5, `Adaptive` without an effort did not think in the probe. `Adaptive` with `Effort::Max` gave reasoning in the first turn.

### Reasoning after a tool result

The beta `interleaved-thinking-2025-05-14` lets the model think again after a tool result. Add it with `anthropic_beta("interleaved-thinking-2025-05-14")`. The probe saw reasoning after a tool result only on Haiku 4.5, with `Enabled` and this beta. There, the model thought after the tool result in 3 of 3 tries with the blocks sent back, and in 0 of 3 tries with the blocks removed. Sonnet 5.5 did not think after a tool result in any variant. The task was easy, so this can be the choice of the model. The probe did not test the beta on Sonnet 5.5.

### The round trip

The stream keeps each reasoning block and each redacted block as a `ContentPart::ProviderData` part with the key `PROVIDER_DATA_KEY` (`"bedrock"`). The next request sends the blocks back unchanged, with `Enabled` or `Adaptive`. The shape of the `data` is private and can change.

- The next request sends a stored block back only when a companion of its own response is in the same wire assistant message. The companion is the text block or the tool call of that response. When the response recorded tool positions, the companion must be a tool call that has a recorded position. A reasoning-only item with no such companion is not sent. When the final wire message of a request is an assistant message, it sends no reasoning. An assistant message that a tool result follows can send its reasoning.
- In the probe, Bedrock did not check the order or the reasoning text. This is a probe result for the tested combinations only (2026-11-29, Sonnet 5.5 and Haiku 4.5). Do not rely on it for other models. Send the stored blocks back unchanged, and do not edit them.
- Bedrock checks the signature. In the probe, it did not check the model or the inference profile that made the block.
- In the probe, blocks from a `us.*` profile worked on a `global.*` profile. Blocks from Haiku 4.5 worked on Sonnet 5.5.
- With `Adaptive`, the provider sends `drop_block`. The probe accepted this on Sonnet 5.5, Sonnet 4.6 and Opus 4.6. The probe could not show that the API drops a block after a changed history.
- Data under `"anthropic"` is not sent to Bedrock. Data under `"bedrock"` is not sent to the Anthropic provider.

### Forced tool choice

With thinking on, Claude rejects a forced tool choice. So the handle uses the native path from the first request. The crate omits `ToolChoice::Required` and `ToolChoice::Tool` and logs a notice. `ResponseFormat::JsonObject` degrades to text. The structured-output conflict errors belong to the forced-tool path, so they do not apply here. The native path still returns an error for `ToolChoice::Tool` with a name that is not a defined tool. It also still returns an error for `ToolChoice::Required` with no tools and no structured response format.

### The `maxTokens` rule

With `Enabled`, `max_output_tokens_default` must be greater than `budget_tokens`. If not, `build()` returns `BuildError::ThinkingBudgetNotBelowMaxTokens`. With no `maxTokens`, the request works in the probe. A small per-request `max_output_tokens` gives the API error unchanged (HTTP 400).

### Cost

The blocks that the next request sends back count as input tokens.

- The probe measured about 50 input tokens for each round on Sonnet 5.5, and 110 to 160 on Haiku 4.5.
- With the interleaved beta, a round cost about 300 input tokens.
- 34 redacted blocks cost about 140 billed tokens. The session token estimate counts the stored data before translation, so it counts about 4,000. The estimate is much too high for redacted blocks, and compaction can start too early.

### Recovery and privacy

If Bedrock rejects one block, each later request of the session fails. To recover, remove every part with `provider == PROVIDER_DATA_KEY` from the stored history. The reasoning text is stored two times: as `Reasoning` and in the provider data. A host that removes `Reasoning` must also remove these parts. If a host removes these parts, the SDK cannot send the blocks back.

## Throttling and quotas

`ThrottlingException` gives `RateLimited`. `RetryingModel` retries it. `ServiceQuotaExceededException` is not mapped, so it gives `Other`. `RetryingModel` does not retry it.

`AccessDeniedException` with the text `INVALID_PAYMENT_INSTRUMENT` gives `QuotaExceeded`. Each other `AccessDeniedException` gives `Refused`. `RetryingModel` retries neither.

This mapping applies when the request is sent and in the stream. A stream exception uses its `:exception-type` header when the payload has no error code. `RetryingModel` retries a stream exception only when it comes before the first `ModelEvent`, because Bedrock's `messageStart` gives none. A stream exception has no `retry_after_ms`. A stream frame with `:message-type: error` uses its `:error-code` and `:error-message`. A modeled exception whose payload fails to decode uses its `:exception-type` header. The message comes from the string `message`, `Message` or `errorMessage` member. If none exists, the message is the payload text, at most 4096 bytes. A stream exception with no string message follows the same rule. For these two frame kinds, only eight codes are classified: `ThrottlingException`, `ServiceUnavailableException`, `ModelNotReadyException`, `InternalServerException`, `ModelStreamErrorException`, `ModelTimeoutException`, `AccessDeniedException` and `ValidationException`. Each other code, for example `ServiceQuotaExceededException`, and a missing code give `Transport`. `RetryingModel` retries `Transport`.

## Credentials and TLS

- **Credential chain:** the standard AWS credential chain — environment variables, `~/.aws/credentials`/`~/.aws/config`, SSO, IMDS, ECS task role, etc. — via `aws-config`. The chain is **lazy**: credential failures surface at `invoke()` time, not at construction.
- **Credential refresh:** `from_env` uses the AWS SDK behavior version `v2026_12_14`. If a credential refresh fails temporarily, the SDK continues to use the cached credentials and tries the refresh again later. This applies to IMDS, the ECS/container endpoint, SSO, web identity and assume role. It does not apply to environment variables, static keys or `credential_process`. If Bedrock rejects credentials as expired, the SDK asks the credential source for new credentials and retries the request. The retry uses new credentials only if the source gives them. For refreshable credentials that are already expired, the provider stops the retry if the cache has no new credentials. See [credential refresh](https://docs.aws.amazon.com/sdkref/latest/guide/feature-credential-refresh.html) in the AWS reference.
  - **Expired token:** the SDK can send refreshable credentials that are already expired. This happens after a failed refresh, or when the source gives expired credentials. Bedrock then rejects them with `ExpiredToken` or `ExpiredTokenException`. The provider returns `ModelError::Transport`, and `RetryingModel` retries it. With the older behavior version, SSO, the ECS/container endpoint, assume role and web identity also gave `Transport`. Before, IMDS gave `Other`. The `Transport` error can continue for up to about 90 seconds after the source is available again. After Bedrock rejects such a credential, the model handle and its clones do not send it again. They return `Transport` without a request until the credential cache gets a new access key. If the credential source then reports `NonRecoverable` or `SourceExpired`, they return `Refused`. For `InvalidConfiguration`, they continue to return `Transport`. Reuse the handle or its clones, because each separate handle sends one request. Parallel calls can each send one request before the first rejection arrives. A late rejection from a parallel call can, in rare cases, cause one more request.
  - Static keys, environment variables and `credential_process` still give `ModelError::Other` for this rejection. `RetryingModel` does not retry `Other`. One send can use more than one credential, for example when a custom provider changes its source. If the last request ends with this rejection, the credential of that request decides the result.
  - A client from `aws_sdk_bedrockruntime::Config::builder()` does not detect this case. A hand-built `SdkConfig` without an identity cache does not detect it either. For these clients the error stays `Other`, and they send the rejected credentials again. To fix this, set the identity cache on the config builder. This needs the `aws-runtime` crate. The cache is the same one that `aws-config` sets for `v2026_12_14`. Do not use `IdentityCache::lazy()` or `no_cache()`.

    ```rust,ignore
    let config = aws_sdk_bedrockruntime::Config::builder()
        .identity_cache(aws_runtime::static_stability::StaticStabilityCache::builder().build())
        // ... other settings
        .build();
    ```

  - The default `RetryPolicy` waits at most about 1.5 seconds in total. The cache does not call the source again for 60 to 90 seconds. The default policy thus does not bridge such an outage. To bridge it, use a longer policy:

    ```rust,ignore
    let policy = RetryPolicy::new()
        .max_attempts(6)
        .base_delay(Duration::from_secs(5))
        .max_delay(Duration::from_secs(60))
        .jitter(false);
    let model = RetryingModel::new(model, policy);
    ```

    The waits are 5, 10, 20, 40 and 60 seconds, 135 seconds in total. This bridges an outage that ends within about 75 seconds after the call starts, not an outage of 135 seconds. With jitter on, the waits can be too short. Without jitter, parallel callers also retry at the same time after throttling. You can also use more attempts. The policy also applies to throttling, 5xx errors and other `Transport` errors.
  - These counts apply to refreshable credentials that are already expired and a client with an identity cache, as from `from_env`. While the cache gives the same credential, one call sends 1 request with it, with any retry policy. Later calls on the handle send none. A forced tool choice on an Anthropic model can add one request.
  - **Permanent credential failure:** the provider returns `ModelError::Refused` when the SDK raises `NonRecoverable`, `SourceExpired` or `InvalidConfiguration`. Examples are a denied assume role, an expired SSO session and a broken `~/.aws/config`. `RetryingModel` does not retry `Refused`. The failed credential load sends no request to Bedrock. For `SourceExpired` and `InvalidConfiguration`, you get no error while the cache can still use its cached credentials.
    - These failures stay `ModelError::Transport`: no credentials found, most network errors to the credential source, and a failed `credential_process`. A broken profile gives its real error one time. Each later call on that client gives `Transport`. After you correct the file, build a new model.
    - Some temporary failures also give `Refused`. A longer `RetryPolicy` does not bridge them. Make a new call later. Examples are:
      - a role that you changed some seconds ago;
      - an EC2 role that is not ready (`AssumeRoleUnauthorizedAccess`);
      - an ECS token file with invalid characters;
      - a network outage or a server error while the SDK refreshes an expired SSO session;
      - a temporary file error in the token cache of an `sso_session` profile.
    - A failed DNS lookup of the ECS credential URI also gives `Refused`. The client keeps this result, so build a new model.
    - STS `InvalidIdentityToken` for web identity gives `Refused`. STS can possibly give this code for a short time. We did not verify this.
  - The SDK starts a refresh up to 60 minutes before the credentials expire. If the SDK reports `NonRecoverable`, for example because of a denied assume role, requests fail at once with `ModelError::Refused`. This also occurs when the cached credentials are still valid.
  - If static session keys expire, the source gives the same keys again. The SDK thus sends the rejected request up to 3 times.
  - If you build your own `SdkConfig` with `v2026_12_14`, do not set `IdentityCache::lazy()` or `no_cache()` with IMDS credentials. These caches do not protect you during an IMDS outage.
- **TLS:** uses `aws-lc-rs` (the workspace's existing crypto provider, already registered by `reqwest`/`async-openai`). Do not enable the `ring` feature on the AWS SDK crates alongside this crate — a second `CryptoProvider` panics.

## Links

- [API reference (docs.rs)](https://docs.rs/paigasus-helikon-providers-bedrock)
- [Guide & concepts](https://smk1085.github.io/paigasus-helikon/) — see [model providers](https://smk1085.github.io/paigasus-helikon/concepts/model-providers.html)
- [Source & issues](https://github.com/SMK1085/paigasus-helikon)

## License

Licensed under either of [Apache-2.0](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-APACHE) or [MIT](https://github.com/SMK1085/paigasus-helikon/blob/main/LICENSE-MIT), at your option.
