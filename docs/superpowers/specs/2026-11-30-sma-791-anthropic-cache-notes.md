# SMA-791: Anthropic prompt cache rules (notes N1 to N5)

Date checked: 2026-11-30. Linear sub-issue: SMA-882.

Later tasks cite these notes by number: N1, N2, N3, N4, N5.

Sources:

- Skill: the `claude-api` skill, file `shared/prompt-caching.md`. Mark: "skill reference".
- Live: <https://platform.claude.com/docs/en/build-with-claude/prompt-caching.md>, fetched 2026-11-30.
- Live: <https://platform.claude.com/docs/en/build-with-claude/context-windows.md>, fetched 2026-11-30.
- Live: <https://platform.claude.com/docs/en/build-with-claude/streaming.md>, fetched 2026-11-30.

All three live pages were fetched. The fetch tool read the first 100000 characters of the prompt caching page in full. It did not read the last 55000 characters in a useful form.

## N1. Prefix order

Rule: the cache prefix is built in this order: `tools`, `system`, `messages`. A breakpoint on the last `system` block caches the tools too.

Live quote: "Cache prefixes are created in the following order: `tools`, `system`, then `messages`."

A moved `cache_control` marker is not part of the prefix. The docs say that blocks marked on an earlier turn are not marked again, but a request within the TTL still reads them from the cache. The skill says the same in other words: "previously-marked blocks are still cache hits".

Source: live prompt caching page (2026-11-30). Skill reference.

Status: confirmed. The live page has no single sentence that says "a moved marker still hits". The multi-turn example on the page shows the same behavior.

## N2. TTL

Rule: use `{"type":"ephemeral","ttl":"1h"}` for the 1-hour TTL. The 5-minute TTL is the default.

The live page shows no `anthropic-beta` header for the 1-hour TTL. It says the 1-hour TTL is available on every platform that supports prompt caching. The old `extended-cache-ttl-2025-04-11` beta header is not needed.

Mixed TTL rule, live quote: "Cache entries with longer TTL must appear before shorter TTLs (that is, a 1-hour cache entry must appear before any 5-minute cache entries)."

One request in this design uses one TTL. The mixed TTL rule does not apply.

Source: live prompt caching page (2026-11-30). Skill reference (`shared/prompt-caching.md`, API reference).

Status: confirmed. No beta header.

## N3. Context window

Status: **differs from the brief and from the spec.** The brief said that a request is rejected when input plus `max_tokens` is above the context window. The live page says the opposite for newer models.

Live quote: "On Claude 4.5 models and newer, if input tokens plus `max_tokens` exceeds the context window size, the API accepts the request. If generation then reaches the context window limit, it stops with `stop_reason: "model_context_window_exceeded"`. On earlier models, the API returns a validation error instead."

Other facts from the same page:

- If the input alone is above the context window, the API returns 400 `invalid_request_error` ("prompt is too long") on every model.
- On earlier models, the beta header `model-context-window-exceeded-2025-08-26` opts in to the `model_context_window_exceeded` behavior.
- These models have a 1M-token context window: Fable 5, 5.1 and 5.2; Mythos 5, 5.1, 5.2 and Preview; Opus 4.6, 4.7, 4.8, 5 and 5.5; Sonnet 4.6, 5 and 5.5; Haiku 5.5. Other Claude models have 200K tokens.
- One request to a 1M model can generate up to 128K output tokens.
- Haiku 5.5 charges more for prompts over 100000 tokens.
- All three input counts (`input_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`) count toward the window. Cached prefixes still use the window.

Effect on the design: the gateway must not expect a 400 from Anthropic for "input plus `max_tokens` too large" on a current model. It must handle the stop reason `model_context_window_exceeded`. A pre-check in the Helikon code is the only way to refuse such a request before the call.

Source: live context windows page (2026-11-30). The skill does not state this rule.

## N4. Usage fields

Rule: `input_tokens` is the uncached remainder only. It counts the tokens after the last cache breakpoint.

Total input is: `input_tokens + cache_read_input_tokens + cache_creation_input_tokens`.

Live quote: `total_input_tokens = cache_read_input_tokens + cache_creation_input_tokens + input_tokens`.

Streaming: the `message_delta` usage can carry all three input fields, not only `output_tokens`. The streaming page says: "The token counts shown in the `usage` field of the `message_delta` event are *cumulative*." The page shows an example `message_delta` with `input_tokens`, `cache_creation_input_tokens`, `cache_read_input_tokens` and `output_tokens`.

Two limits on this finding:

- Other examples on the same page show a `message_delta` with only `output_tokens`, or with no `usage` at all. The input fields are therefore optional in `message_delta`. The parser must treat each field as optional.
- `message_start` also carries a `usage` object with the input fields and a small `output_tokens`. The last value seen for a field is the best value, because the counts are cumulative.

Source: live prompt caching page and live streaming page (2026-11-30). Skill reference (`shared/prompt-caching.md`, usage section).

Status: confirmed. Add the rule "each input field is optional in `message_delta`".

## N5. Thinking blocks and the lookback

Thinking rule, live quote: "On Claude Opus 4.5 and later Opus models, Claude Sonnet 4.6 and later Sonnet models, Claude Haiku 5.5, and every Claude Fable and Claude Mythos model, thinking blocks are preserved by default, so the cache remains valid. On other models, all previously cached thinking blocks are stripped from context, and any messages that follow those thinking blocks are removed from the cache."

So on the models in scope, a plain user message after a tool loop does not break the messages cache. A change to the thinking configuration (mode or budget) always invalidates the message blocks. The cache stays valid when only tool results are sent as user messages.

Lookback, live quote: "The system checks at most 20 positions for each breakpoint, counting the breakpoint itself as the first." On the Claude API, a run of consecutive `tool_use` blocks counts as one position. A run of consecutive `tool_result` blocks also counts as one position. The page states the run rule for the Claude API. It does not confirm the rule for other platforms.

No live request was made in Task 1.

Live check, Task 7 (2026-12-01): the test `live_cache_hint_reads_across_runs_with_tool_calls_and_thinking` (`tests/live.rs`, `#[ignore]`) passed against the real API. It made six requests: three runs (A, B, C), each with one tool call and one final answer. Token counts from the provider's usage events:

| Call | Input | Cache read | Cache write |
| --- | ---: | ---: | ---: |
| A1 | 9836 | 0 | 9832 |
| A2 | 9895 | 9832 | 61 |
| B1 | 9908 | 9727 | 177 |
| B2 | 10060 | 9904 | 154 |
| C1 | 9985 | 9869 | 112 |
| C2 | 10098 | 9981 | 115 |

Measured:

- Inside a run, the second call reads the first call's prompt from the cache.
- Between runs, the first call of B and of C reads about 98% and 99% of its input from the cache.
- Over the six calls, 82% of the input tokens are cache reads.

Inferred, not measured: B1 reads 9727 tokens, which is less than the 9832 tokens that A1 writes. So B1 probably reuses the fixed prefix but not the history of run A. C1 reads 9869 tokens, so it probably reuses the history end that B marked. The output does not show the marker positions.

Limits of this check:

- It does not prove that thinking blocks survive in the cache.
- It finds a marker that is missing from run B, or from runs B and C. It does not find a marker that is missing from run C only.
- The history is small. The part that C1 reuses beyond B1's read is 142 tokens.
- It tests this provider only. It does not test the breakpoints of the Paigasus agent host.

Source: live prompt caching page and live context windows page (2026-11-30). Skill reference. Live run (2026-12-01).

Status: confirmed from the docs. Cache reads inside a run and between runs are measured. Thinking blocks are not measured.

## Minimum cacheable prefix per model

Live values (live prompt caching page, 2026-11-30):

| Model | Minimum prefix |
| --- | ---: |
| Fable 5, 5.1, 5.2; Mythos 5, 5.1, 5.2; Opus 5, Opus 5.5; Sonnet 5.5; Haiku 5.5 | 512 tokens |
| Opus 4.8; Sonnet 5; Sonnet 4.6; Sonnet 4.5; Opus 4.1; Opus 4; Sonnet 4 | 1024 tokens |
| Opus 4.7; Mythos Preview | 2048 tokens |
| Opus 4.6; Opus 4.5; Haiku 4.5 | 4096 tokens |

A shorter prefix is processed without caching. The API returns no error. The skill gives the same values.

Status: **differs from the spec.** Spec section 5 says "about 1024 for Sonnet, 2048 for Opus". For Sonnet 5.5 and Opus 5.5 the minimum is 512 tokens. The PR B simulator must use a per-model table and not one value per family. The minimum is not monotonic across versions: Opus 4.6 and Haiku 4.5 need 4096 tokens.

## Decision: beta header (Task 1 Step 5)

N2 confirms that `ttl: "1h"` needs no beta header. Task 6 sends no `anthropic-beta` header for the cache TTL. Do not add the Task 6 Step 3 change to `build_headers`.
