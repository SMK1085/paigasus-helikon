# SMA-1033 part 1: Helikon `store` and reasoning replay — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `OpenAiModel::responses` can run a tool loop with `store: false`, and sends the reasoning items back in their original order.

**Architecture:** The Responses translator records the layout of each response from the raw events and emits it as one `ModelEvent::ProviderData`. The request translator uses the layout to rebuild the output items. All changes are in the crate `paigasus-helikon-providers-openai`.

**Tech Stack:** Rust (MSRV 1.95), async-openai 0.43, serde_json, wiremock, tokio.

**Spec:** `docs/superpowers/specs/2026-12-26-sma-983-responses-store-and-replay-design.md`, section 5 (and D4–D7, D9, D10, F1–F7, F11). Its origin is `2026-12-26-sma-1033-agent-host-responses-api-design.md` in paigasus-core. Part 2 is `2026-12-26-sma-1033-part-2-agent-host.md`. It starts after the Helikon release.

## Global Constraints

- Repository: `/Users/smaschek/dev/paigasus/paigasus-helikon`. Work in a new worktree from `origin/main` (`c53e451f` or later), never in the main checkout. Two other worktrees belong to other sessions: do not touch them.
- Branch: `feature/sma-983-responses-store-and-reasoning-replay`. One PR for SMA-983 and SMA-980.
- Commit and PR title form: `feat(providers-openai): SMA-983 <lowercase subject>`. Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.
- Do not bump a version by hand. release-plz does it.
- Every public item has rustdoc (`missing_docs`). Docs use Simplified Technical English.
- No reasoning content, `encrypted_content`, tool argument or vendor message in a log line, at any level. Log targets start with `paigasus::openai::`.
- A layout never makes a request fail. Capture never ends a stream with an error.
- Core and the other provider crates do not change.
- Provider data key: `"openai_responses"`. Layout version: `1`.
- Do not print the OpenAI key, and do not put it in a command line, a file of the repository or a log. Do not install host software.

Paths below are relative to `crates/paigasus-helikon-providers-openai/`.

## Review Focus

- Text with characters of more than one byte (emoji, umlauts) in two messages: each message gets its own text, and no slice panics. (Task 4)
- A response cut by `max_output_tokens` after a reasoning item: the next request has no reasoning item with nothing after it. (Task 4)
- A cancel between the refused request and the second request: no second request goes out. (Task 6)
- A history with turns of another provider or of a Helikon version before this one: it goes out as today. (Task 4)
- Two agents with different models in one history (handoff): only the reasoning of the same model goes out, and the calls and texts of both do. (Task 4)

## File map

| File | Responsibility |
|---|---|
| `src/translate/layout.rs` (new) | The layout type, its JSON form, the capture from raw events, the replay of one group |
| `src/translate/request.rs` | `to_responses_input` stays. New `to_input_items` finds the groups and calls the replay |
| `src/backend/responses.rs` | Uses the capture, the in-band error read, the log line, the second request |
| `src/backend/transport.rs` | `post_sse` also gives the vendor error code |
| `src/error.rs` | `upstream-error` in `inband_status` |
| `src/builder.rs`, `src/model.rs`, `src/lib.rs` | `store(bool)`, the exported key |
| `tests/responses_replay_wire.rs` (new) | Wire tests of the full loop |

---

### Task 1: Live spike (gate)

Needs an OpenAI key from Sven, as the path of a key file outside the repositories. **If there is no key, stop.**

**Files:**
- Create: `spike.py` in the session scratchpad (not committed)
- Modify: section 5.0 of the spec in paigasus-core (the results)

- [x] **Step 1: Write `spike.py`** with the Python standard library only. It reads the key from the file in `OPENAI_API_KEY_FILE`. It lists `/v1/models` and selects `gpt-6-luna`, and the newest GPT-6.2 or later model if there is one. Every request has `stream: true` and `store: false`.

  Turn 1 has a function tool `lookup(city: string, unit: string)`, `strict: true`, and the prompt `First write one sentence about your plan. Then call lookup for Berlin, and use its answer to choose the next city to look up.` It repeats until a response has a reasoning item and a call (maximum 5 times). The items come from `response.output_item.done`.

  Turn 2 replays these items plus the `function_call_output`, in these forms, 3 times each:

| Case | Form of the replay |
|---|---|
| A | Reasoning as received. Messages as `{"type":"message","id","role":"assistant","status":"completed","phase","content":[{"type":"output_text","text","annotations":[],"logprobs":null}]}`. Calls with `id`, without `status`. This is the exact form that async-openai writes. |
| B | As A, but no `id` on messages and calls. Messages as `{"type":"message","role":"assistant","content":"<text>","phase"}` |
| C | As A, but `arguments` with the other key order |
| D | As A, but 8 characters in the middle of `encrypted_content` are changed |
| E | As A, but the user message has one more text part before the prompt (the memory case, F10) |
| F | As A, but no reasoning item |

  For each request it prints the HTTP status, the error `code` and `type`, the length of `input_transformations`, and the `type` and reason field of each entry. It prints no key, no `encrypted_content` and no full message.

- [x] **Step 2: Run it** on each selected model. Expected: a table with 18 rows for each model.

- [x] **Step 3: Apply the rules of spec 5.0.** A works with `[]`: send ids. A is refused and B works: send no ids. A and B both give removed items: **stop, Sven decides**. D gives another code: use that code in Task 6. E and F are for information.

- [x] **Step 4: Write the results** as a table into section 5.0 of the spec, with the models and the date. If the result changes section 5.2 or 5.4, change that section too. Commit in paigasus-core: `docs(repo): record the responses replay spike for sma-1033`.

---

### Task 2: Worktree, design doc and `store(bool)`

**Files:**
- Create: `docs/superpowers/specs/2026-12-26-sma-983-responses-store-and-replay-design.md` and a copy of this plan in `docs/superpowers/plans/` (Helikon repository root)
- Modify: `src/builder.rs`, `src/model.rs`, `src/backend/responses.rs` (`build_request`), `src/backend/chat.rs` (`build_request`)
- Test: `src/builder.rs`, and the `tests` modules of the two backends

**Interfaces:**
- Produces: `OpenAiModelBuilder::store(self, store: bool) -> Self`; field `pub(crate) store: Option<bool>` on `OpenAiModel`.

- [ ] **Step 1: Make the worktree**: `git -C /Users/smaschek/dev/paigasus/paigasus-helikon worktree add .claude/worktrees/sma-983 -b feature/sma-983-responses-store-and-reasoning-replay origin/main`. Run `cargo test -p paigasus-helikon-providers-openai` there. Expected: PASS (the baseline).
- [ ] **Step 2: Write the design doc.** It holds section 5 of the spec with the spike results, D4–D7, D9, D10, F1–F7 and F11, so that it can stand alone. Commit.
- [ ] **Step 3: Write the failing tests** `store_reaches_the_responses_body` and `store_reaches_the_chat_body`. Serialize the result of `build_request`:

| Builder | Responses body | Chat body |
|---|---|---|
| no `store` | no key `store`, no key `include` | no key `store` |
| `store(false)` | `store == false`, `include == ["reasoning.encrypted_content"]` | `store == false`, no `include` |
| `store(true)` | `store == true`, no `include` | `store == true`, no `include` |

- [ ] **Step 4: Run** `cargo test -p paigasus-helikon-providers-openai store_reaches`. Expected: FAIL, no method `store`.
- [ ] **Step 5: Implement.** The rustdoc of `store` says: the default sends no field and OpenAI then stores the response; `previous_response_id` needs a stored response; with `false` on Responses the provider asks for the encrypted reasoning. Add `store` to the `Debug` output of `OpenAiModel`.
- [ ] **Step 6: Run** the crate tests. Expected: PASS. **Commit** `feat(providers-openai): SMA-983 add the store option`.

---

### Task 3: Layout type and capture

**Files:**
- Create: `src/translate/layout.rs`
- Modify: `src/translate/mod.rs`, `src/lib.rs`, `src/backend/responses.rs`
- Test: `src/translate/layout.rs`, `src/backend/responses.rs`
- Create: `tests/fixtures/responses_reasoning_then_call_recorded.txt`, a copy of `gpt-6.1-sol__reasoning_then_call.sse` from paigasus-core (`rs/crates/libs/paigasus-gateway-core/tests/fixtures/responses/recorded/`)

**Interfaces:**
- Produces:

```rust
/// lib.rs re-exports it.
pub const PROVIDER_DATA_KEY: &str = "openai_responses";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Origin { pub provider: String, pub model: String }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Entry {
    /// The raw item without its `type` key.
    Reasoning { item: serde_json::Map<String, Value> },
    Message { id: Option<String>, phase: Option<String>, chars: usize },
    Call { id: Option<String>, call_id: String, arguments: String },
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Layout { pub v: u32, pub origin: Origin, pub items: Vec<Entry> }
impl Layout {
    /// `None` for an unknown `v` or a wrong shape.
    pub(crate) fn parse(data: &Value) -> Option<Layout>;
}

pub(crate) struct Capture { /* BTreeMap<u64, Option<Entry>> by output_index; None = item left out */ }
impl Capture {
    pub(crate) fn new(origin: Origin) -> Self;
    /// Reads `response.output_item.done`, and fills gaps from `response.output` of
    /// `response.completed` and `response.incomplete`. Call it before `prune_unread`.
    pub(crate) fn observe(&mut self, event: &Value);
    /// The event of the response, or `None` if it has no reasoning item and no `phase`.
    pub(crate) fn finish(&mut self) -> Option<ModelEvent>;
}
```

  `ResponsesTranslator::with_origin(Origin) -> Self` is new, and `invoke` uses it. `new()` stays for the unit tests and gives no capture. `ResponsesTranslator::observe(&mut self, event: &Value)` forwards to the capture.

- [ ] **Step 1: Write the failing capture tests** in `layout.rs`. Each one feeds JSON events and compares `finish()` with the full expected JSON:

| Test | Input | Expected |
|---|---|---|
| `captures_the_items_in_output_index_order` | `done` events in the order 2, 0, 1: call, reasoning, message (`phase: "commentary"`, text `Hé`) | items reasoning, message (`chars: 2`), call |
| `chars_counts_text_and_refusal` | content `output_text` `ab` and `refusal` `cde` | `chars: 5` |
| `a_missing_done_event_comes_from_the_terminal_output` | `done` for 0 only; terminal output has 0 and 1 | both items; item 0 has the `encrypted_content` of the `done` event, not of the terminal event |
| `no_reasoning_and_no_phase_gives_no_part` | message without `phase`, and a call | `None` |
| `a_phase_without_reasoning_gives_a_part` | message with `final_answer` | one part |
| `an_unknown_phase_is_no_phase` | reasoning, message with `phase: "draft"` | message entry with `phase: null` |
| `an_incomplete_call_is_left_out` | call with `status: "incomplete"` | no call entry |
| `an_unknown_item_type_is_other` | `{"type":"future_call"}` between reasoning and call | `other` at that position |
| `a_malformed_item_is_left_out` | reasoning with `summary: 7`, then a good one | the good one only |
| `arguments_stay_byte_identical` | arguments `{"b": 1,  "a": 2}` | the same string |

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai layout`. Expected: FAIL (the module does not exist).
- [ ] **Step 3: Implement `layout.rs`.** Validate a reasoning item with `serde_json::from_value::<ReasoningItem>` and store the raw map. The known phases are `commentary` and `final_answer`. The debug line of a malformed item holds `SafeType` of the item type and no other text.
- [ ] **Step 4: Write the failing translator tests** in `responses.rs`: `provider_data_comes_before_usage_and_finish` (for `response.completed` and `response.incomplete`; the event kinds end with `ProviderData, Usage, Finish`; `call_id` is `None`), `a_failed_response_gives_no_provider_data`, and `the_recorded_stream_gives_a_layout` (the recorded fixture gives the entries reasoning, call, and the origin `openai` / the model id of the builder).
- [ ] **Step 5: Implement.** In `invoke`, call `translator.observe(&value)` directly before `prune_unread`. In the two terminal arms, put `capture.finish()` after the swept calls and before `terminal_events`.
- [ ] **Step 6: Run** the crate tests. Expected: PASS. An existing test that now sees one more event on a stream with reasoning is a correct change: update its expected list. **Commit** `feat(providers-openai): SMA-980 capture the layout of a response`.

---

### Task 4: Replay

**Files:**
- Modify: `src/translate/layout.rs`, `src/translate/request.rs`, `src/backend/responses.rs` (`build_request`)
- Test: `src/translate/layout.rs`, `src/translate/request.rs`

**Interfaces:**
- Consumes: `Layout`, `Entry`, `Origin`, `PROVIDER_DATA_KEY` (Task 3), `OpenAiModel::store` (Task 2).
- Produces:

```rust
pub(crate) struct Replay<'a> {
    pub origin: &'a Origin,
    /// `true` with `store(false)`: a reasoning item without `encrypted_content` stays out.
    pub need_encrypted: bool,
    /// `false` for the second request of Task 6: no reasoning item at all.
    pub reasoning: bool,
}
/// `None` = ignore all layouts (`previous_response_id` is set).
pub(crate) fn to_input_items(items: &[Item], replay: Option<&Replay<'_>>) -> Result<Vec<InputItem>, serde_json::Error>;
/// In responses.rs; `reasoning` goes into `Replay`.
fn build_request(model: &OpenAiModel, request: &ModelRequest, reasoning: bool) -> Result<CreateResponse, ModelError>;
```

A group is an assistant message with a part of our key, plus the `Item::ToolCall`s directly after it. Calls nested as `ContentPart::ToolUse` come before them. The rules are in spec 5.2 "Replay". The replay sends no `id` on a message or a call: OpenAI refuses such an id if its reasoning item is not in the request (design 5.0). A message entry is an `EasyInputMessage` with string content and `phase`. A reasoning item goes out unchanged, with its `id`.

Algorithm for one group (the order of the two passes matters):

1. Pass 1 gives each non-reasoning entry its item, or marks it as left out. It takes each call out of the group when it is used.
2. Pass 2 walks the entries backward with `next_present: bool`, which starts as `false`. A non-reasoning entry sets it to "this entry is in the request". A reasoning entry stays only if `next_present` is true and the other three conditions hold. It does not change `next_present`.
3. Output: the text first if the layout has no message entry, then the entries, then the calls with no entry in their group order.
4. Convert the group with `from_value::<Vec<InputItem>>`. On an error, use the form of today for this group.

- [ ] **Step 1: Write the failing tests.** Origin `openai`/`m`, `need_encrypted: true`, `reasoning: true`, unless the row says other. `R1` is a reasoning entry with content; `C(a)` is the call `a`; `M(n)` is a message entry with `chars: n`:

| Test | Group and layout | Output items |
|---|---|---|
| `calls_go_back_in_layout_order` | calls a, b; `R1 C(b) R2 C(a)` | R1, b, R2, a |
| `two_messages_get_their_text_and_phase` | text `Grüße 👋done`; `M(7, commentary) M(4, final_answer)` | two messages, `Grüße 👋` and `done`, with their phases |
| `another_text_length_gives_one_message` | text `changed`; `M(3) M(9)` | one message, `changed`, with the phase of the first |
| `text_without_a_message_entry_goes_first` | text and call a; `R1 C(a)` | message, R1, a |
| `an_empty_message_entry_is_left_out` | no text, call a; `M(0) R1 C(a)` | R1, a |
| `reasoning_before_an_empty_message_is_left_out` | no text; `R1 M(0)` | nothing |
| `a_missing_call_drops_its_reasoning` | call a; `R1 C(gone) R2 C(a)` | R2, a |
| `an_unlisted_call_goes_last` | calls a, x; `R1 C(a)` | R1, a, x |
| `one_call_id_twice_uses_the_call_once` | call a; `C(a) R1 C(a)` | a |
| `trailing_reasoning_is_left_out` | text; `M R1` | message |
| `reasoning_before_other_is_left_out` | call a; `R1 other C(a)` | a |
| `two_reasoning_items_before_one_call_stay` | call a; `R1 R2 C(a)` | R1, R2, a |
| `another_origin_drops_only_the_reasoning` | origin model `n`; `R1 C(a)` | a, with the stored arguments |
| `no_message_or_call_has_an_id` | text and call a, all entries with ids; `M R1 C(a)` | no `id` key on the message and the call; R1 keeps its `id` |
| `another_provider_name_drops_the_reasoning` | origin provider `openai_compatible` | a |
| `no_encrypted_content_with_store_false` | reasoning without content | a. With `need_encrypted: false`: R1, a |
| `reasoning_off_drops_all_reasoning` | `reasoning: false`; `R1 C(a)` | a |
| `equal_arguments_use_the_stored_string` | args `{"a":2,"b":1}`; stored `{"b": 1, "a": 2}` | the stored string |
| `changed_arguments_use_the_call` | args `{"a":3}`; stored `{"a": 2}` | `{"a":3}` |
| `nested_tool_use_is_in_the_group` | `ToolUse` a in the message, `ToolCall` b after it | both in layout order |
| `a_bad_layout_gives_the_form_of_today` | `v: 2`; `items: 7`; `data: null` | equal to `to_responses_input` for the same items |
| `the_first_layout_part_counts` | two parts with our key | the first |
| `no_replay_ignores_every_layout` | `replay: None` | equal to `to_responses_input` |
| `a_foreign_part_changes_nothing` | key `gemini` | equal to `to_responses_input` |
| `sorted_keys_keep_the_arguments` | the part after a JSON round trip with sorted object keys | equal to the output before the round trip |

- [ ] **Step 2: Run** `cargo test -p paigasus-helikon-providers-openai translate`. Expected: FAIL.
- [ ] **Step 3: Implement** the replay and `to_input_items`. Items outside a group use the code of `to_responses_input`, so the two share one function for each item. `build_request` passes `None` if `previous_response_id` is set.
- [ ] **Step 4: Write `an_unusable_layout_never_fails_the_request`** at the level of `build_request`: for each row of the table and for each JSON type in place of each layout field, `build_request` gives `Ok`.
- [ ] **Step 5: Run** the crate tests. Expected: PASS, with no change to the existing `to_responses_input` tests. **Commit** `feat(providers-openai): SMA-980 send the reasoning items back`.

---

### Task 5: In-band error read and the removed-items log line

**Files:**
- Modify: `src/error.rs` (`inband_status`, module docs), `src/backend/responses.rs` (`invoke`)
- Test: `src/error.rs`, `src/backend/responses.rs`

- [ ] **Step 1: Write the failing tests:**
  - `the_gateway_error_frame_is_unavailable`: `run_responses` with one text delta event, then these exact bytes: `\n\nevent: error\ndata: {"type":"error","code":"upstream-error","message":"upstream stream error","param":null}\n\n`. Compare them with `RESPONSES_TERMINAL_SSE_ERROR` in paigasus-core before you write them. The last item is `Err(ModelError::Unavailable)`.
  - `an_error_event_reads_an_integer_code`: `{"type":"error","code":503}` gives `Unavailable`.
  - `an_error_event_after_the_terminal_event_is_dropped`: no `Err` after `Finish`.
  - `upstream_error_is_a_500` in `error.rs`: `inband_status(Some("upstream-error"), None)` is `Some(500)`. An HTTP 400 with this code stays `Rejected`.
  - `removed_input_items_are_logged_once`: a `response.completed` with `input_transformations: [{"type":"x","reason":"SENTINEL"},{}]` logs one INFO line with `removed_items = 2` and the model name, and no `SENTINEL`. An empty list, a missing key and a wrong type log nothing.
- [ ] **Step 2: Run them.** Expected: FAIL (the first one gives `Other`).
- [ ] **Step 3: Implement.** In `invoke`, after `parse_json`: if `type` is `error`, map the object with `map_inband_error` and pass it through the terminal guard (`gate_stream_error`). Keep the existing WARN line (`kind = "api_error"`, the variant, no message). Read `input_transformations` before `prune_unread`, because `RESPONSE_KEYS` removes it. Update the comment of `map_inband_error`, which names the Chat stream only.
- [ ] **Step 4: Run** the crate tests. Expected: PASS. **Commit** `fix(providers-openai): SMA-983 map the gateway stream error to unavailable`.

---

### Task 6: A refused reasoning item

**Files:**
- Modify: `src/backend/transport.rs`, `src/backend/responses.rs`, `src/backend/chat.rs`
- Test: `tests/responses_replay_wire.rs` (new)

**Interfaces:**
- Consumes: `build_request(model, request, reasoning)` (Task 4).
- Produces: `post_sse` returns `Result<SseStream, PostError>`:

```rust
/// A failed POST. `code` is the `error.code` of the body, for a decision only: never log it.
pub(crate) struct PostError { pub error: ModelError, pub code: Option<String> }
```

- [ ] **Step 1: Write the failing wire tests.** The history has one layout group with a reasoning item. The 400 body is `{"error":{"message":"SENTINEL","type":"invalid_request_error","code":"invalid_encrypted_content"}}` (the code from the spike). The 404 body is `{"error":{"message":"Item with id 'SENTINEL' not found.","type":"invalid_request_error","code":null}}`:

| Test | Server answers | Expected |
|---|---|---|
| `a_refused_reasoning_item_gives_one_more_request` | 400, then a text stream | the run completes; 2 requests; the second body has no `reasoning` item and the same other items |
| `the_second_error_counts` | 400, then 503 | `Unavailable`; 2 requests |
| `a_second_refusal_ends_it` | 400, 400 | `Rejected`; 2 requests, not more |
| `no_reasoning_no_second_request` | 400, with a history with no reasoning | `Rejected`; 1 request |
| `a_deleted_stored_item_gives_one_more_request` | 404, then a text stream; no `store`, reasoning without `encrypted_content` | the run completes; 2 requests; no `reasoning` item in the second |
| `a_404_with_encrypted_reasoning_gives_no_second_request` | 404; all reasoning items have `encrypted_content` | the error of today for 404; 1 request |
| `another_400_gives_no_second_request` | 400 with code `invalid_prompt` | `Rejected`; 1 request |
| `a_cancel_stops_the_second_request` | 400 after 200 ms; the token is cancelled at 50 ms | no item; 1 request |

  In the unit tests of `responses.rs`, `a_refused_reasoning_item_does_not_leak`: `SENTINEL` is in no log line (`assert_no_sentinel_in_logs`), and in no error text for the row `the_second_error_counts`. There is exactly one WARN line.
- [ ] **Step 2: Run them.** Expected: FAIL (1 request).
- [ ] **Step 3: Implement.** The condition is design 5.4: HTTP 400 with the code and an `InputItem::Item(Item::Reasoning(_))` in the first body, or HTTP 404 and such an item without `encrypted_content`. If the `ModelError` does not hold the status, `PostError` gets a `status: Option<u16>` field. Build the second body only then. Both POSTs run in the `select!` with `cancel`. The Chat backend uses `.error` only.
- [ ] **Step 4: Run** the crate tests. Expected: PASS. **Commit** `feat(providers-openai): SMA-980 retry once without a refused reasoning item`.

---

### Task 7: Full loop, live test, docs and PR

**Files:**
- Modify: `tests/responses_replay_wire.rs`, `tests/live.rs`, `README.md`, `src/lib.rs` (crate docs)
- Modify: `docs/book/src/concepts/model-providers.md`, and `core-primitives.md` where it names the provider data keys (Helikon repository root)

- [ ] **Step 1: Write `a_tool_loop_sends_the_reasoning_back`.** A `TokioRunner` runs an `LlmAgent` with one tool on a wiremock server with three streams: reasoning + two calls (b before a), reasoning + call, text. Assert: 3 requests; each has `store: false`; body 2 has `reasoning, call_b, reasoning, call_a` in the order of the stream, and the exact `arguments` strings; body 3 starts with the full `input` of body 2.
- [ ] **Step 2: Write `the_encrypted_content_is_in_no_log_line`.** The same loop with `encrypted_content: "MARKER"`: the marker is in body 2, and in no captured log line at DEBUG and above. Use the `test_tracing` helpers in the unit tests, with `assert_canary`.
- [ ] **Step 3: Add the live test** `responses_tool_loop_without_store` (`#[ignore]`, `key_set()` guard): `gpt-6-luna` with `store(false)`, a tool, and a prompt that needs two tool turns. Assert: a final text, two tool turns or more, and no log line with `removed_items`. A model from the environment variable `OPENAI_LIVE_REPLAY_MODEL` runs too, if it is set.
- [ ] **Step 4: Update the docs.** Replace the sentence "The Responses API stores responses by default (`store: true`). The adapter does not change this." in the README and the book. The new text has `store(false)`, the replay rule (same provider name and model name), the second request, the INFO line, and that a changed history can make OpenAI remove the reasoning. Correct the passages that say that an `error` event is a typed event with a string `message`. Name `PROVIDER_DATA_KEY`. The rustdoc of the crate gets the same facts.
- [ ] **Step 5: Run every gate** of the list in the Helikon `CLAUDE.md` ("reproduce every CI gate locally"), and `mdbook build docs/book`. Run the live tests with the key: `cargo test -p paigasus-helikon-providers-openai --test live -- --ignored`. Expected: all PASS. Report a gate that cannot run on this host.
- [ ] **Step 6: Prove that the tests bite.** Remove each line, run the tests, and put it back: the `observe` call; the `finish()` call in the `response.completed` arm; the origin check; the `next_present` check; the `include` value. Each time at least one test fails, and the crate compiles.
- [ ] **Step 7: Commit, push and open the PR** `feat(providers-openai): SMA-983 add store and send reasoning items back`. The body has `Closes SMA-983` and `Closes SMA-980`, and names SMA-1033 as the consumer without a closing word. Run the review loop.
- [ ] **Step 8: Stop.** Sven merges the PR and then the release PR. After the release, read the published versions of `paigasus-helikon`, `-providers-openai`, `-providers-anthropic` and `-sessions-testkit` from crates.io. Part 2 needs them.
