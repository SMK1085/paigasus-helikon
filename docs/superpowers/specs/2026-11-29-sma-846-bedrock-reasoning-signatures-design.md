# SMA-846: send Claude reasoning blocks back on Bedrock

Linear: [SMA-846](https://linear.app/smaschek/issue/SMA-846). Builds on the SMA-827 provider-data
carrier (`2026-11-20-sma-827-gemini-thought-signatures-design.md`), the SMA-840 Anthropic design
(`2026-11-21-sma-840-anthropic-thinking-signatures-design.md`, including its "Prefix check" and
"CodeRabbit round 1" sections) and the SMA-854 text positions
(`2026-11-22-anthropic-per-text-block-positions-design.md`). Read those three first. Where this
document says "as the Anthropic crate", it means the merged code in
`crates/paigasus-helikon-providers-anthropic/src`, not the first SMA-840 text.

Revised on 2026-11-29 after a builder check, an adversarial challenge (verdict "needs rework") and
a fourth probe. The changelog is at the end.

## Intent

With Claude reasoning on, a Bedrock Converse response can hold `reasoningContent` blocks: a
`reasoningText` block (text and signature) or a `redactedContent` block (bytes). In a tool loop,
the next request must send these blocks back unchanged, so that the model keeps its reasoning.
Today the Bedrock provider loses them:

- The stream emits `ReasoningContentBlockDelta::Text` as a `ReasoningDelta`, but it drops
  `Signature` and `RedactedContent` (`src/stream.rs`, "round-trip not yet supported").
- The request translator drops `ContentPart::Reasoning` with a warning and ignores every
  `ContentPart::ProviderData` part (`src/translate/request.rs`).
- The provider has no thinking setting. It never sends `thinking`, so Claude models on Bedrock
  do not think at all today (probe, below).

Sven decided (2026-11-29) to build the full round trip **and** a thinking setting in the same
ticket, after a second probe confirmed the gain (below).

## Probe results (2026-11-29)

Script: `docs/superpowers/probes/2026-11-29-sma-846-bedrock-reasoning-probe.py` (Python and boto3;
modes `settings`, `stream`, `roundtrip_sonnet`, `roundtrip_haiku`, `redacted`, `prefix`, `history`,
`multiround`, `interactions`, `followup`). It reads `AWS_PROFILE`, `AWS_DEFAULT_REGION`,
`SONNET_MODEL` and `HAIKU_MODEL`. It prints lengths and SHA-256 prefixes, never a signature,
redacted bytes or an account id. Raw captures are not in the repo.

Models: `us.anthropic.claude-sonnet-5-5`, `us.anthropic.claude-haiku-4-5-20251001-v1:0`, and in
the `followup` mode also `global.anthropic.claude-sonnet-5-5`, `us.anthropic.claude-sonnet-4-6`
and `us.anthropic.claude-opus-4-6-v1`. Region `us-east-1`. About 80 requests in total. All results
are HTTP 200 unless the row says otherwise.

**Streamed or not.** The provider uses only `ConverseStream`. Turn 1 was streamed in all modes.
Turn 2 and turn 3 used the non-streamed `Converse` API in the modes `roundtrip_*`, `history`,
`multiround` and `interactions`, and most `settings` rows did too. The `followup` mode streamed
every request, and it confirmed the round trip on `ConverseStream` (row "Turn 2 streamed" below).
The probe script sent `maxTokens: 8000` on every request, except the `followup` rows that test
`maxTokens`.

### Settings

| Request | Result |
|---|---|
| Sonnet 5.5, no `thinking` field (3 tries) | does not think |
| Sonnet 5.5, `thinking: {type: adaptive}`, no effort | does not think |
| Sonnet 5.5, adaptive + `output_config: {effort: max}` | thinks: empty text, signature of 800 to 860 characters |
| Sonnet 5.5, `thinking.type: enabled` | 400 `"thinking.type.enabled" is not supported for this model. Use "thinking.type.adaptive" and "output_config.effort"` |
| Sonnet 5.5, adaptive + `block_binding: {prefix_mismatch_behavior: drop_block}`, no beta | 400 `thinking.adaptive.block_binding: Extra inputs are not permitted` |
| Sonnet 5.5, adaptive + `block_binding` + `anthropic_beta: ["thinking-binding-controls-2026-08-01"]` | thinks |
| Sonnet 4.6 and Opus 4.6, adaptive + effort max + `block_binding` + beta (streamed) | thinks |
| Haiku 4.5, `thinking: {type: enabled, budget_tokens: 2048}` | thinks: text of 440 to 580 characters, signature of 900 to 1090 |
| Haiku 4.5, enabled 2048 and enabled 16000, **no** `maxTokens` (streamed) | thinks |
| Haiku 4.5, enabled 2048, `maxTokens: 1024` (streamed) | 400 ``max_tokens` must be greater than `thinking.budget_tokens`.`` |
| Haiku 4.5, `anthropic_beta: ["interleaved-thinking-2025-05-14"]` | accepted |
| `effort: high` alone: Sonnet 5.5 / Haiku 4.5 | 200 / 400 `This model does not support the effort parameter.` |
| Native `outputConfig.textFormat` (JSON schema) + thinking, both models, no tools | thinks, valid JSON, no conflict with `additionalModelRequestFields.output_config` |
| `toolChoice` `tool` or `any` + thinking: Haiku 4.5 | 400 `Thinking may not be enabled when tool_choice forces tool use.` |
| `toolChoice` `tool` or `any` + thinking: Sonnet 5.5 | 400 `tool_choice: type "tool" and "any" are not supported for this model.` (the existing static rule) |
| `toolChoice` `auto` + thinking, both models | thinks, calls the tool |
| `additionalModelRequestFields.tool_choice: {"type": "none"}` + thinking keys + `toolConfig`, blocks kept, both models (streamed) | plain text, no tool call |

Bedrock accepts `thinking`, `output_config` and `anthropic_beta` as top-level keys of
`additionalModelRequestFields`.

### Stream wire format

- A reasoning block **and a text block** have **no** `contentBlockStart`. The first event of such
  a block is a `contentBlockDelta`. Only a `toolUse` block has a start event. Then
  `contentBlockStop` for each block.
- Sonnet 5.5: one `reasoningContent.text` delta with an empty string, one `signature` delta
  (not split), stop; then text deltas and stop (when there is text); then `toolUse`.
- Haiku 4.5: 20 to 30 or more reasoning `text` deltas, one `signature` delta, stop; then text;
  then `toolUse`.
- A redacted block has its own index, one `redactedContent` delta (316 to 360 bytes) and its own
  stop. Haiku 4.5 with the redacted-thinking test trigger string gave 34 redacted blocks in one
  response, no reasoning text, then `toolUse`.
- Order in all responses: reasoning (index 0 and up), then text if any, then `toolUse`.
  No interleaved reasoning inside one response was seen.
- `messageStop` had no `additionalModelResponseFields`.

### Round trip (turn 2 = turn-1 assistant content + `toolResult`)

| Shape | Sonnet 5.5 | Haiku 4.5 |
|---|---|---|
| Blocks sent back unchanged | 200 (520 input tokens) | 200 (815) |
| Turn 2 streamed, blocks kept | 200 | 200 |
| Blocks removed | 200 (470) | 200 (660) |
| One signature changed | 400 `messages.1.content.0: Invalid signature in thinking block` | 400, same |
| `toolUse` before the reasoning block | 200 | 200 |
| Reasoning text changed | 200 | 200 |
| Empty text, valid signature | 200 | 200 |
| Blocks kept, thinking setting omitted | 200 | 200 |
| `[reasoning, text "\n\n", toolUse]` (streamed) | 200 | 200 |
| Assistant message with only reasoning, then user text | 200 | 200 |
| 34 redacted blocks sent back | - | 200 (847; 711 with the blocks removed) |
| `system` changed between turns, no binding | 200, thinks | - |
| Turn 3 with the blocks of turns 1 and 2 | 200 | 200 |
| Reasoning block after a text block in one message | 200 | - |
| Blocks from `us.*` sent to `global.anthropic.claude-sonnet-5-5` | 200 | - |
| Haiku 4.5 blocks sent to Sonnet 5.5 | 200 | - |

### The gain (two-step tool loop, 3 tries each)

| Setting | Turn 2 thinks, blocks kept | Turn 2 thinks, blocks removed |
|---|---|---|
| Sonnet 5.5, adaptive + effort max | 0 of 3 | 0 of 3 |
| Sonnet 5.5, adaptive + max + binding | 0 of 3 | - |
| Haiku 4.5, enabled, no beta | 0 of 3 | 0 of 3 |
| **Haiku 4.5, enabled + interleaved beta** | **3 of 3** | **0 of 3** |

### What the probe shows

1. On Bedrock, the round trip has a measurable gain only with the interleaved-thinking beta on
   Haiku 4.5. This agrees with SMA-840 finding 3. Sonnet 5.5 did not think after a tool result in
   any variant. The task was easy, so this can be the model's own choice and not an API limit. On
   Sonnet 5.5, `Adaptive` with `Effort::Max` gives reasoning in turn 1 for certain; the probe did
   not show reasoning after a tool result.
2. Bedrock checks the signature. It does not check the order, the reasoning text, the model or
   the inference profile that made the block. A block with empty text and a signature is valid.
3. The prefix check did not reject a changed `system` on this account (the account type is not
   known). `block_binding` with the beta is accepted on Sonnet 5.5, Sonnet 4.6 and Opus 4.6, but
   the probe could not show if a block was dropped.
4. The blocks cost input tokens: about 50 for each round on Sonnet 5.5, 110 to 160 on Haiku 4.5,
   about 300 with the interleaved beta, about 140 for 34 redacted blocks.

Not tested: Opus 5.5, Haiku 5.5, Fable, the 4.5 models other than Haiku 4.5; interleaved reasoning
inside one response; more than three rounds; a harder task on Sonnet 5.5; the interleaved beta on
Sonnet 5.5; `outputConfig` together with tools; a whitespace-only text block as the last block of
an assistant message; a real `block_binding` mismatch; a new account with the prefix check; a
prompt-router ARN.

## Goals

1. The Bedrock builder can turn Claude reasoning on: `ExtendedThinking`, `Effort` and Anthropic
   beta flags, sent in `additionalModelRequestFields`.
2. For a handle of the Anthropic family, the stream keeps each `reasoningText` block (text and
   signature) and each `redactedContent` block whole, in the SMA-827 carrier, with its response
   index.
3. When thinking is on, the request translator sends the blocks of each assistant message back
   unchanged, at their original positions relative to the text blocks and the `toolUse` blocks of
   the same response (the SMA-840 and SMA-854 rules, as the Anthropic crate applies them).
4. A response with no kept reasoning block writes no provider data. Its items, its session record
   and its next request stay byte-identical to `main`.
5. A history with no Bedrock provider data, or a handle with `ExtendedThinking::Disabled`, gives
   the same `messages` and `system` as `main`. A handle with no new setting gives the same request
   as `main`.

## Non-goals

- A change to `paigasus-helikon-core`.
- A shared crate for the Anthropic and Bedrock provider-data code. The Bedrock crate does not
  depend on the Anthropic crate. The code follows the same pattern, but it is a separate copy.
- Replay of blocks across providers. Data under the key `"anthropic"` (the Anthropic API) is not
  sent to Bedrock, and data under `"bedrock"` is not sent to the Anthropic API. A host that moves a
  session from one to the other loses the earlier reasoning, with no error.
- Reasoning for families other than Anthropic (for example DeepSeek R1 or Nova reasoning). Their
  wire format and their rules are not probed. The stream keeps no block for them.
- A check of a setting against a model inside the Anthropic family. A combination that the model
  rejects (for example `Enabled` on Sonnet 5.5, or an effort on Haiku 4.5, or a prompt router
  that picks a model that rejects the keys) gives the API error unchanged. The README lists the
  probed combinations.
- A model or key check on a block before it goes back. A rejected block gives the API error
  unchanged. The README documents the recovery.

## Anti-goals

- Provider data on a response with no kept reasoning block, or on a handle of another family. The
  SMA-827 rollback note says that an older core fails on the `provider_data` variant.
- A changed request for a history without Bedrock provider data, or for `ExtendedThinking::Disabled`
  (apart from the effort and beta keys that the caller sets).
- A failure or warning because of another provider's provider data.
- A new failure on a shape that `main` sends today and the API accepts (hand-off transcripts,
  resumed sessions, SMA-824 and SMA-834 joined rounds, dropped assistant items between a result and
  a user turn).

## Approaches

Sven picked these on 2026-11-29, after the probes.

**Scope.**
- **Picked: round trip and thinking setting together.** Without a setting, Claude on Bedrock does
  not think, and the round trip has nothing to keep.
- Rejected: the round trip only, with a follow-up for the setting. It does nothing for current
  models, and the live test cannot run.
- Rejected: replay of every block that a model sends by default, with no setting. No model was
  seen to think by default, and it gives the replay without `block_binding`.

**Data shape.**
- **Picked: the SMA-840/SMA-854 shape.** One provider-data part for each kept reasoning block, and
  one position part for each text block and each `toolUse` block. The translator sorts each source
  message by response index. Reviewers know the pattern, and it keeps the exact order that
  `drop_block` needs.
- Rejected: positions without the SMA-854 text split. A response with two text blocks goes back
  with one joined text block, and `drop_block` can then drop a reasoning block after the second
  text.
- Rejected: reasoning blocks first, then text, then `toolUse`. It loses interleaved order.

**Builder surface.**
- **Picked: typed options** `extended_thinking`, `effort` and `anthropic_beta`, with the type
  names of the Anthropic crate.
- Rejected: options without a beta. The only measured gain needs the interleaved beta.
- Rejected: one raw `additionalModelRequestFields` merge hook. It is untyped, and it cannot keep
  `block_binding` and the replay rule in agreement.

**Translator mechanism** (a call made in this revision, not by Sven; it changes no behavior that a
user sees).
- **Picked: translate, check, strip, translate again.** Described in "Request translator".
- Rejected: a port of the Anthropic tentative-and-rollback mechanism. Its rollback needs the
  messages before the save point to stay unchanged. The Bedrock translator appends to the last
  message of the same role at four sites (`request.rs:59-79, 85-104, 150-157, 227-235`), so that
  condition does not hold.
- Rejected: a look-ahead over the items. It cannot know which wire message a later tool call
  goes into.

## Design

### Builder and settings (`src/settings.rs`, new; `src/builder.rs`)

- New public types in the Bedrock crate, re-exported from `lib.rs`, with the same names, variants
  and docs as the Anthropic crate (`crates/paigasus-helikon-providers-anthropic/src/settings.rs`),
  adapted to Bedrock:
  - `#[non_exhaustive] enum ExtendedThinking { #[default] Disabled, Enabled { budget_tokens: u32 }, Adaptive }`;
  - `#[non_exhaustive] enum Effort { Low, Medium, High, XHigh, Max }` with a private `as_str`.
- New `BedrockModelBuilder` methods:
  - `extended_thinking(ExtendedThinking)`;
  - `effort(Effort)`;
  - `anthropic_beta(impl Into<String>)`. The name differs from the Anthropic crate's `beta`,
    because on Bedrock it is a field of `additionalModelRequestFields`, not an HTTP header. Each
    call adds one flag, in call order. A repeated flag is sent once (the Anthropic crate does not
    remove repeated user flags; here the list is a JSON array, so the rule is simple to keep).
- `build()` errors:
  - `BuildError::NotAnthropicFamily` (the builder can change the name) when any of the three is
    set and the effective family (after `.family(...)`, in any call order) is not
    `ModelFamily::Anthropic`. A caller with an opaque ARN sets `.family(ModelFamily::Anthropic)`.
  - A new error when `ExtendedThinking::Enabled { budget_tokens }` is set together with
    `max_output_tokens_default(n)` and `n <= budget_tokens` (probe: HTTP 400 on every request).
    A per-request `max_output_tokens` that is too small gives the API error unchanged. With no
    `maxTokens` at all, the request works (probe, budget 16000).
- `Config` gets the three values. When `ExtendedThinking` is not `Disabled`, the default
  capabilities get `with_reasoning()` (an explicit `.capabilities(...)` call still wins). In this
  crate the `reasoning` flag follows the setting, because without the setting Claude on Bedrock
  does not think. In the Anthropic crate it follows the model. The rustdoc says this.
- `AdditionalFields` (`src/translate/additional.rs`) gets the new fields, and `to_value` writes:
  - `Enabled { budget_tokens }`: `"thinking": {"type": "enabled", "budget_tokens": N}`;
  - `Adaptive`: `"thinking": {"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}`,
    and `thinking-binding-controls-2026-08-01` goes into the beta list once, also when the caller
    added it;
  - `Effort`: `"output_config": {"effort": "<level>"}`;
  - a non-empty beta list: `"anthropic_beta": [...]`, the caller's flags in order, then the binding
    flag if it is not already in the list.
  - `Disabled` with no effort and no beta writes none of these keys.
- **One place.** One function adds the thinking keys to the `AdditionalFields` of a prepared
  request, after the path split, so that every path gets them: the forced-tool path, the native
  structured-output path, the fallback request and both `tool_choice: None` strategies.
  `apply_tool_choice_none` makes a new `AdditionalFields` (`tool_choice_none.rs:45-51, 105`), so the
  keys must be added after it, or kept through it. Unit tests check the keys on each path.

### Forced tool choice with thinking on (`src/policy.rs`, `src/translate/native.rs`)

The API rejects a forced `toolChoice` with thinking on (probe). The rule:

- With `ExtendedThinking` not `Disabled`, `ForcedChoicePolicy` returns `OutputPath::Native` for
  every request of the handle, from the first request (the same effect as the static rule). The
  policy constructor gets the thinking flag as a new argument.
- On the native path, the existing code omits a caller's `ToolChoice::Required` or
  `ToolChoice::Tool` and logs a notice once for each handle (`native.rs:136-146`). This is the
  behavior with thinking on. The notice text changes for this case, because the current text says
  "this model rejects a forced tool choice" (`policy.rs:95-100`). The new text says that the
  choice is omitted because extended thinking is on.
- Other native-path effects that now apply to a thinking handle on any Claude model, not only on
  Sonnet 5.5, are documented in the README: `ResponseFormat::JsonObject` degrades to text
  (`native.rs:68-71`), and the two conflict errors at `translate/mod.rs:206-225` do not apply.
- `ToolChoice::None` keeps its strategy (`AnthropicNoneField`): `tool_choice: {"type": "none"}`
  goes in the same `additionalModelRequestFields` document as the thinking keys (probe: plain
  text, no tool call).
- Effort or a beta alone (with `Disabled`) does not change the path. Only thinking makes the API
  reject a forced choice.
- The run-time fallback (`fallback.rs`) stays unchanged. With the native path from the first
  request, it does not run for a thinking handle.

### Carrier key and data shapes (`src/lib.rs`, `src/provider_data.rs`, new)

- `pub const PROVIDER_DATA_KEY: &str = "bedrock";` in `lib.rs`. The rustdoc says that a host may
  filter parts by this key, but the `data` shape is private to the crate and can change.
- One private serde type with a `kind` tag, in the style of
  `crates/paigasus-helikon-providers-anthropic/src/provider_data.rs`:
  - `{"kind":"block","index":n,"block":{"type":"reasoning_text","text":"…","signature":"…"}}`, `call_id: None`;
  - `{"kind":"block","index":n,"block":{"type":"redacted","data":"<base64>"}}`, `call_id: None`.
    `data` is standard base64 with padding (the workspace `base64` crate; add
    `base64 = { workspace = true }` to the Bedrock `Cargo.toml`) of the bytes as received;
  - `{"kind":"text","index":n,"bytes":b}`, `call_id: None`, one for each text block (SMA-854).
    `bytes` is required, because no older Bedrock data exists;
  - `{"kind":"tool_use","index":n}`, `call_id: Some(id)`, where `id` is the `toolUseId`.
- `index` is the Converse `contentBlockIndex` of the response, stored as `u32`. The stream does not
  record a block with a negative index (debug log).
- No `deny_unknown_fields`, so that a later version can add a field (for example a family for a
  replay to another model).
- Block checks, on read and on write: `reasoning_text` needs a string `text` (an empty string is
  valid) and a non-empty `signature`; `redacted` needs a non-empty `data` that decodes as base64 to
  at least one byte.
- A parse error is logged without the serde error text, because that text can hold data (as the
  Anthropic crate, `provider_data.rs:130-136`).

### Stream (`src/stream.rs`)

The stream keeps blocks only when the handle's family is `Anthropic`. `StreamTranslator` gets a
flag for this, set in `model.rs` as for `native` and `forbid_tool_calls`. With the flag off, the
stream behaves as today, except that the `Signature` and `RedactedContent` debug lines stay.

- **Reasoning state.** A new map keyed by `contentBlockIndex`, separate from `blocks`, because
  Bedrock sends no start event for a reasoning block. A reasoning delta for an index with no state
  creates the state.
  - `Text(t)`: append to the text, and still emit `ReasoningDelta` (an empty `t` emits as today).
  - `Signature(s)`: append to the signature.
  - `RedactedContent(b)`: append the bytes to a redacted state.
  - A state that gets both text or signature deltas and redacted deltas is not kept (debug log,
    index only).
  - `Unknown`: ignored, as today.
- **Text state.** Bedrock sends no start event for a text block either (probe). A text delta for
  an index with no state creates a text state, which counts the UTF-8 bytes of its `TokenDelta`
  texts. Reasoning text does not count. A text block that has a start event (an older or other
  shape) uses the same state. Synthesized structured-output JSON is not text: it adds to no count.
- **Stop.** On `contentBlockStop` for index `n`:
  1. call the existing `emit_unnamed(n)` first, so that a `toolUse` with no input delta sets
     `name_emitted`;
  2. remove the reasoning state for `n`, if any, and emit a `block` part when it passes the block
     check; a block that fails the check is not kept (debug log, index and type only);
  3. for a text state, record `{"kind":"text","index":n,"bytes":b}`;
  4. for a `toolUse`, record `{"kind":"tool_use","index":n}` with its call id, only when
     `name_emitted` is true and never for the synthesized structured-output tool.
  A second stop for the same index finds no state.
- A state that has no stop when the stream ends is not kept (debug log). This includes a stop after
  the terminal event, which `contentBlockStop` ignores today.
- Position records wait until the stream emits the first `block` part of the response. Then all
  waiting records go out, and later records go out at their block stop. A response with no `block`
  part emits no position record (Goal 4).
- Log lines hold only the index and the block type, never content.

### Request translator (`src/translate/request.rs`, `src/translate/mod.rs`)

**Gate.** `build_request` checks the gate once, before the path split. The gate is on when the
handle has `ExtendedThinking` not `Disabled` (the SMA-840 CodeRabbit round 1 rule: no replay
without a thinking setting). With the gate off, the items go to the `main`
translator as they are. The gate-off path ignores the Bedrock parts, so the strip is no longer
needed (CodeRabbit round 1). `main` already ignores every `ProviderData` part, so this path gives
the `main` messages. All three callers of
`items_to_messages` (`translate/mod.rs:232, 256`, `native.rs:57`) get the same items.

**Terms.** A **source message** is one `Item::AssistantMessage` with the `toolUse` blocks that
come from it: its own `ContentPart::ToolUse` parts, and the `Item::ToolCall` items that follow it
before the next `AssistantMessage` or the next user message with a part that is not a tool
result. A `ToolResult` does not end a source message (the SMA-827 rule). A **group** is the set of
blocks of one source message inside one wire assistant message.

**Mechanism: translate, check, strip, translate again.** With the gate on:

1. **Sources.** For each source message, collect its parts with `provider == PROVIDER_DATA_KEY`
   that parse and pass the block check. Ignore other providers' parts with no log. Skip a part that
   does not parse, with a debug log. A source with no valid `block` part gets no slots at all: its
   position parts are ignored, and it builds as on `main`.
2. **Translate** the items with the existing control flow (flush, coalesce, the SMA-824 and SMA-834
   join rules, `round_is_answered`), but into an internal message list. Each assistant block in it
   carries an optional slot: its source (group) id and its sort key. Reasoning blocks are added to
   the content of their item before the text block, so that the control flow sees them. The SDK
   `Message` values are built only at the end.
   - **Join rule (SMA-834).** An assistant block list joins an open round when every block is
     `toolUse` or reasoning, results are pending, and `!round_is_answered(...)`.
   - **Sort keys**, as the Anthropic crate: a `block` part gets its `index`; the text block gets
     its text position (one block, with a split plan, see step 5); with no text position, the text
     key is just before the first `toolUse` of the group, or after every block when there is none;
     a `toolUse` gets the index of the `tool_use` position with the same `call_id`, taken in order,
     so that a repeated id stays correct; with no position, it goes after every keyed block. A
     position whose `toolUse` is gone is ignored. A `toolUse` that a split moves to another wire
     message loses its key there.
3. **Check (the merged Anthropic keep rule).** For each group with reasoning blocks:
   - the group keeps its reasoning only when its own text block or its own `toolUse` block is in
     the same wire message (`Slot::is_kept_by` in the Anthropic crate);
   - a group whose source has `tool_use` positions needs at least one of its own `toolUse` blocks
     that took a position;
   - the last assistant message of the request keeps no reasoning (as the Anthropic crate,
     `into_output`).
   A wire message with no text block and no `toolUse` block fails this check for every group in it.
4. **Strip and translate again.** When any group fails, remove every Bedrock part of each failed
   source from the items and go back to step 2. Each pass only adds sources to the stripped set,
   so the loop ends after at most one pass for each source. A stripped source builds exactly as on
   `main`, and it has no slots. This handles the cases that the Anthropic crate handles with its
   rollback: a reasoning-only item between a result and a user turn
   (`dropped_assistant_between_result_and_user_keeps_one_user_turn`), a hand-off transcript, and a
   `Length` finish after a reasoning block.
5. **Text pieces (SMA-854).** For each text block that keeps its slot and whose source is
   splittable, cut the joined text into pieces at the stored byte counts. Each piece gets the key
   of its text position. A message is splittable only when the byte counts add up to the joined
   text exactly, and every cut is on a UTF-8 boundary. A text position of zero bytes gives no
   piece. A blank piece (empty or whitespace-only) is
   never sent as its own block: it joins the next non-blank piece when no reasoning block lies
   between them, else the previous non-blank piece when no reasoning block lies between them. The
   joined piece keeps the key of the non-blank piece. When neither exists, the message is not
   splittable. Else (a failed check) it sends one joined text block, as today. This rule is
   stricter than SMA-854 on purpose: Bedrock rejects a whitespace-only text block in some positions
   (SMA-824 probe B2), and the probe tested only one position (`[reasoning, "\n\n", toolUse]`,
   accepted). A whitespace-only joined text gets no block, as today. (Revised after the local
   CodeRabbit review on 2026-11-29: the first rule refused the whole split for any blank piece,
   and the joined fallback could then move a later text before a reasoning block.)
6. **Sort** each group by key (stable), and never compare keys of different groups. Then build the
   SDK messages. Reasoning blocks become `ContentBlock::ReasoningContent(
   ReasoningContentBlock::ReasoningText(ReasoningTextBlock { text, signature }))` or
   `ReasoningContentBlock::RedactedContent(Blob::new(decoded))`, rebuilt from known fields only.
7. `ContentPart::Reasoning` is never sent. Its drop logs at debug level, not warn.
8. **Which turns.** Every assistant message in the history, as SMA-840 "Which turns send blocks
   back".

The `TextHistory` strategy of `tool_choice_none.rs` (`history_as_text`) applies only to families
other than Anthropic (`family.rs:118-128`). The build check allows thinking only for Anthropic, so
reasoning blocks never reach it. A debug assertion or a test pins this.

There is no cache rule: the Bedrock provider sends no `cachePoint`.

**Test projections.** `to_wire_json` (`translate/mod.rs`) and `messages_to_wire_json`
(`request.rs`) get a `reasoningContent` arm, so that unit tests and snapshots show the blocks of
the fake fixtures. Live tests never print a projection, a request or a block: they print only
lengths and booleans.

### Core

No change. The accumulator stores the provider-data parts in arrival order in the turn's
`AssistantMessage`, after `Reasoning` and `Text`. The token estimate counts the `Reasoning` text
and the serialized `data` (`token_counter.rs:49`). For redacted blocks the estimate is much too
high: 34 redacted blocks are about 16,000 characters of base64, about 4,000 estimated tokens, but
the probe measured about 140 billed input tokens. The README says this.

On Sonnet 5.5 a tool-only turn now gives an `AssistantMessage` that holds only provider data,
because its reasoning text is empty (`core/src/model.rs:668-681`).

## Tests

- Stream unit tests, with SDK events built as in the existing tests. **No text block and no
  reasoning block has a start event** in the fixtures, as on the wire. Fake signatures and fake
  bytes only:
  - Sonnet shape: empty reasoning text delta, signature, stop, text, stop, `toolUse`: `block`,
    `text`, `tool_use` parts;
  - Haiku shape: many reasoning text deltas, signature, stop, text, `toolUse`; `ReasoningDelta`
    still emitted;
  - several redacted blocks, then `toolUse`;
  - two text blocks around a reasoning block (synthetic): two `text` records with byte counts;
  - a reasoning block with no signature: no provider data at all;
  - a reasoning block with no stop before the end: not kept;
  - a repeated stop: nothing new;
  - a `toolUse` with no input delta: its position comes after `emit_unnamed`;
  - a response with no reasoning: no provider data (the existing tests keep their output);
  - interleaved (synthetic): reasoning, `toolUse`, reasoning, `toolUse`;
  - the synthesized structured-output tool gives no `tool_use` position and no text count;
  - a handle of another family: no provider data;
  - `reasoning_signature_delta_is_dropped` is replaced by a test of the new behavior.
- Round-trip tests: stream translator, then `ModelTurnAccumulator::finish`, then the translator.
  The assistant content equals the original blocks in the original order.
- A session round trip, as in SMA-827: `SessionRecorder`, then `project()`, then the translator.
- Request tests: no Bedrock data gives the same messages as `main`; `Disabled` with Bedrock data
  gives the same messages as `main`; foreign provider data is ignored; a malformed part and a
  failed block check are skipped; a repeated `toolUse` id; an orphan position part; a source with
  only position parts; the SMA-834 join with reasoning in both forms; a hand-off transcript; the
  last assistant message; `dropped_assistant_between_result_and_user_keeps_one_user_turn` and the
  other SMA-824 tests with Bedrock blocks added (they must give the `main` messages); a group that
  loses its calls inside a joined wire message (the challenger's `[user, A{r_a, t1}, B{text}]`
  case); a blank text piece; the strip loop over two failing sources.
- Builder and `additional.rs` tests: the JSON for each `ExtendedThinking` and `Effort` value; the
  binding beta added once; beta order and a repeated flag; the `NotAnthropicFamily` error with the
  family override in both call orders; the budget error; `Disabled` writes no key; the thinking
  keys on each path (forced tool, native, fallback, `AnthropicNoneField`); the policy path with
  thinking on; the new notice text; snapshots for the new shapes.
- Live tests, `#[ignore]`, in `src/` under `#[cfg(test)]`, because `build_request` is
  `pub(crate)` and the tests must read the translated request. They run from the dev host with
  the AWS credential chain, not in CI. Each reads its model id from an environment variable and
  skips loudly when it is not set. The doc comment gives the probed ids as examples. Each sets
  `max_output_tokens` above the budget. Turn 1 is tried up to 3 times until it has a tool call
  and a `block` part, and the test fails with a clear message after that.
  1. Sonnet 5.5, `Adaptive` + `Effort::Max`: a two-turn tool loop. It asserts that the turn-2
     request holds the turn-1 signature, and that turn 2 ends with `Finish` and no error.
  2. Haiku 4.5, `Enabled { budget_tokens: 2048 }` +
     `anthropic_beta("interleaved-thinking-2025-05-14")`: the two-step `lookup_order` /
     `lookup_customer` task of the probe. It asserts that turn 2 has a `block` part again (3 of 3
     in the probe). If it fails, the message says that this can be the model's choice; a failure
     of this test alone does not block a merge.
  3. Haiku 4.5, `Enabled`, with the redacted-thinking trigger string: the turn-2 request holds
     every redacted block, and turn 2 has no error.
  4. An `LlmAgent` loop with a real tool and a recording `Model` wrapper: the second request holds
     the signature, and the run completes.
  5. Haiku 4.5, `Enabled` + a JSON schema `ResponseFormat`: the request has `outputConfig` and no
     `toolChoice`, and the answer is valid JSON. (Sonnet 5.5 is on the native path already through
     the static rule, so it would test nothing new.)

## Docs and release

- Crate rustdoc for `PROVIDER_DATA_KEY`, `ExtendedThinking`, `Effort` and the new builder methods.
- Bedrock `README.md`: replace "Reasoning content … no extra configuration is required" with:
  the settings; which probed model accepts which setting (Sonnet 5.5: `Adaptive` and effort;
  Sonnet 4.6 and Opus 4.6: `Adaptive`; Haiku 4.5: `Enabled`, no effort); the interleaved beta and
  what a user gets (on Sonnet 5.5, reasoning in turn 1; reasoning after a tool result was seen
  only on Haiku 4.5 with the beta); the round trip; the forced-choice rule and the other native-path
  effects; the `maxTokens` rule; that blocks work across inference profiles and models (probe); the
  token cost and the redacted estimate; and the recovery and privacy notes of SMA-840 (remove every
  part with `provider == PROVIDER_DATA_KEY`; the text is stored two times).
- The book: `docs/book/src/concepts/model-providers.md`, `core-primitives.md` and `sessions.md`,
  where they list the provider-data keys; `agent-loop.md:77` (the provider-data-only message, now
  also on Bedrock Sonnet 5.5).
- The conformance suite: the Bedrock subject declines the thinking scenario because it "serves an
  anthropic thinking block" (`tests/provider-stream-conformance/tests/conformance.rs:348-349`).
  Update the reason, or add a Bedrock thinking scenario if the suite's provenance rule allows a
  transcription from the probe's event sequence.
- Commit type `fix(providers)`, as SMA-840. The change is additive (new public items, no removed
  or changed item; `BuildError` and the new enums must be `#[non_exhaustive]`, else check), so no
  breaking bump. Release-plz does the version bump.
- PR rollback note: core does not change, so a rollback of only the Bedrock crate is safe (`main`
  ignores every `ProviderData` part in both translator arms, `request.rs:139, 198`). A rollback of
  core below the SMA-827 version stays unsafe.
- The commit body states the cost: the blocks add input tokens.
- SMA-876 (Nova structured-output tool name) has only a spec on its branch. It touches the
  synthesized tool, not `items_to_messages`. Expect a small rebase at most.

## Left to the builder

- Module and helper names, and where the waiting position records live in `StreamTranslator`.
- The data structure of the internal message list and the slots.
- The environment variable names for the live-test model ids.
- The exact names of the new `BuildError` variants and the notice text.

## Changelog of the 2026-11-29 revision

From the builder check:
- The forced-choice rule now says what the code does: the caller's choice is omitted with a
  notice. (The first draft said it was sent and failed.)
- The stream keeps blocks for every setting of a Claude handle; only the replay checks the
  setting. Stated in "Stream".
- No non-streamed path exists (`model.rs` uses only `converse_stream`). The live tests run from
  the dev host and are not CI gates.
- A setting that a model rejects gives the API error unchanged (non-goal).

From the challenger (verdict "needs rework"), folded in:
- BLOCKER, forced choice: one rule (native path for the whole handle, notice), new notice text,
  native-path effects documented.
- BLOCKER, translator: the mechanism is now "translate, check, strip, translate again" on an
  internal list, with the gate in one place.
- MAJOR: the merged per-group keep rule replaces the wire-message rule; a source with no valid
  `block` part gets no slots.
- MAJOR: text blocks have no start event (confirmed by the fourth probe); the stream creates the
  text state on the first delta.
- MAJOR: a blank text piece makes the message not splittable.
- MAJOR: rule 9 (`history_as_text`) is replaced: that path cannot get reasoning; the
  `AnthropicNoneField` path keeps the blocks and was probed (plain text, 200).
- MAJOR: the budget build error; the probe showed that no `maxTokens` works.
- MAJOR: the stream keeps blocks only for the Anthropic family.
- MAJOR: live test 5 runs on Haiku 4.5; turn 1 gets up to 3 tries; `max_output_tokens` is set.
- MINOR: streamed and non-streamed probe rows are marked; Goals 4 and 5 say "messages and
  system"; the `anthropic_beta` name is explained; the gate and the keys are in one place; the
  `toolUse` position comes after `emit_unnamed`; the log and print rules; `u32` index, required
  `bytes`, no `deny_unknown_fields`; the docs gaps; the reasoning flag rule; the redacted token
  estimate; wording of the family-override note.
- Questions answered by the fourth probe: blocks work across `us.*` and `global.*` and across
  models; Sonnet 4.6 and Opus 4.6 accept the binding. A prompt-router ARN gets the API error
  unchanged (non-goal). Effort or a beta alone does not change the forced-choice path.

Rejected:
- "An internal AWS profile name in a public repository": the profile name `maip-dev-admin` is
  already in many committed plans, and it is not a secret. The spec no longer names it, but the
  probe script and the earlier plans keep it.
