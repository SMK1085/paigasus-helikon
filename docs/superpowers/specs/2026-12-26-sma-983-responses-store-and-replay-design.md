# SMA-983 and SMA-980: `store` and reasoning replay on the OpenAI Responses API

Status: approved by Sven on 2026-12-26. Linear: SMA-983, SMA-980. Crate:
`paigasus-helikon-providers-openai`. The origin of this document is the spec
`2026-12-26-sma-1033-agent-host-responses-api-design.md` in the repository `paigasus-core`.

## 1. Intent

Some OpenAI models do not accept function tools on Chat Completions, or accept them only with no
reasoning. An agent with tools on such a model must use the Responses API. The Paigasus agent host
is such a caller. It must run a tool loop where the vendor stores no state. So it keeps the encrypted
reasoning items in its own session history and sends them back.

## 2. Goals and limits

Goals:

- `OpenAiModel::responses` can run a tool loop with `store: false`.
- Each request after the first one has the reasoning items of the earlier turns, in their original
  order.

Limits:

- A history that the translator cannot rebuild must not make a request fail.
- Reasoning content, encrypted or not, must not be in a log line or an error text.

## 3. Decisions

| Id | Decision | By |
|---|---|---|
| D4 | A caller sends back all reasoning items of the stored history, not only those of the current run. OpenAI says to replay all items, and it leaves out the ones that it does not use. On GPT-6.2 and later, OpenAI removes the items that follow a changed history (F3). So a caller that changes its history between runs keeps this reasoning only inside one run. Rejected: only the reasoning of the current run (smaller requests, but it loses the reasoning of earlier runs where it still works). | author |
| D5 | The reasoning items go back only to the model that made them: the same provider name and the same model name. `phase` goes back only with the same provider name. All other parts of the layout still apply. | author |
| D6 | With `store(false)`, Helikon also sends `include: ["reasoning.encrypted_content"]`. OpenAI now returns the content by default and calls the value legacy, but still accepts it. Other vendors can need it. OpenAI accepted it for `gpt-4.1`, which has no reasoning (a recorded live request). | author |
| D7 | Helikon reads an in-band Responses `error` event from the raw JSON and maps the code `upstream-error` to `Unavailable` (section 5.3). | author |
| D9 | A live spike against OpenAI comes before the implementation (section 5.0). A caller can store the layout for a long time, so its format must be correct in the first release. | author |
| D10 | If the vendor refuses a reasoning item (400 `invalid_encrypted_content`, or 400, 404 or 422 with a reasoning item without `encrypted_content`), Helikon sends the request one more time with no reasoning items (section 5.4). Without this, a caller that keeps the history fails on each later request. | author |

The response layout (section 5.2) is one `ProviderData` part for each response. Rejected: one part
for each reasoning item (parallel calls can go back in another order, and `phase` is lost).
Rejected: state at the vendor with `previous_response_id` (the vendor must store no state).

## 4. Facts that the design depends on

OpenAI docs, read on 2026-12-26 (guides "Reasoning", "Function calling", "Conversation state",
"Keep the prefix unchanged"):

- F1. In stateless mode, the client sends all output items back in their original order.
- F2. The complete `encrypted_content` is in `response.output_item.done`. The value in the terminal
  event is different (26 of 26 recorded streams), so the two are never compared.
- F3. OpenAI removes reasoning items that do not fit (another model family, another organization).
  From GPT-6.2, it also removes the items that follow a changed history. The docs describe removal,
  not an error. The response field `input_transformations` shows it.
- F4. The client sends back the `phase` of each assistant message.
- F5. Not documented: if other whitespace or key order in `arguments` is a changed history, and if
  a missing item `id` is one.

Code of Helikon and of the caller:

- F6. Core merges all text of a turn into one part and sorts the tool calls of a turn by `call_id`.
  A `ProviderData` part passes through core unchanged. Its position has no meaning.
- F7. A caller can store `ProviderData` parts as JSON (the agent host uses `jsonb`) and send them
  back. The key order of objects can change on that way. Strings do not change, except that the
  agent host replaces U+0000.
- F11. `async-openai` converts all input items in one step. It knows only two `phase` values, so one
  unknown value fails the full request.

## 5. Design

Only the crate `paigasus-helikon-providers-openai` changes. Core and the other providers do not change.

### 5.0 The live spike (a gate before the implementation)

It uses a small script, a GPT-6 model with tools, `store: false` in every call, and a GPT-6.2 or
later model if the account has one. It answers:

1. Does the vendor accept replayed messages and calls with their `id`, and without it?
2. Is `input_transformations` empty in each case? Is it empty if `arguments` has another key order?
3. What is the answer to a damaged `encrypted_content`: status, code and message?

Rules for the result:

- The replay sends the `id` values if the vendor accepts them, because the docs say to replay the
  items as they are. If the vendor refuses them, the replay leaves them out.
- If both forms give removed items inside one tool loop, the work stops and Sven decides.
- If question 3 gives another code than `invalid_encrypted_content`, section 5.4 uses that code. If
  the vendor drops the item with no error, section 5.4 stays for other vendors.

**Results, 2026-12-26.** Live requests with `store: false`, 3 for each case. The first response had a
commentary message, a reasoning item and a call. `gpt-6-luna` ran with the default effort,
`gpt-6.3-astra` with effort `high`, because it did not reason on the first prompt.

| Replay | `gpt-6-luna` | `gpt-6.3-astra` |
|---|---|---|
| With ids, in the form that `async-openai` writes | 200, nothing removed | 200, nothing removed |
| No ids on messages and calls | 200, nothing removed | 200, nothing removed |
| Other key order in `arguments` | 200, nothing removed | 200, nothing removed |
| Damaged `encrypted_content` | 400 `invalid_encrypted_content` | 400 `invalid_encrypted_content` |
| One more text part before the prompt | 200, nothing removed | 200, 1 reasoning item removed, `prefix_mismatch` |
| No reasoning item | 200, nothing removed | 200, nothing removed |

The replay sends no `id` on messages and calls. This changes the first rule above. A second set of
live requests on the same day, two for each case, gave the reason:

| Replay | No `store` in the request | `store: false` |
|---|---|---|
| Ids on messages and calls, reasoning left out | **400**: the item "was provided without its required 'reasoning' item" | 200 |
| No ids on messages and calls, reasoning left out | 200 | 200 |
| No ids on messages and calls, with reasoning | 200, nothing removed | 200, nothing removed |
| Reasoning with an unknown `id` and no `encrypted_content` | **404**: the item is "not found" | not tested |

The 400 has no code. The replay leaves reasoning out after a change of the model and in the second
request of section 5.4, so ids can make a request fail. The form without ids works in each case. The
404 case used an `id` that OpenAI does not know. A deletion was not tested. This 404 is the
expected answer after OpenAI deletes a stored response, so section 5.4 handles it too. The
`include` value of D6 gives 200 on `gpt-4o`, `gpt-4o-mini`, `gpt-4.1` and `gpt-4.1-mini`.

Two more live results of 2026-12-26:

- `gpt-4o`, `gpt-4o-mini`, `gpt-4.1`, `gpt-4.1-mini`, `gpt-6-astra`, `gpt-6.1-sol` and
  `gpt-6.3-astra` accept the `phase` of a `gpt-6-luna` message. So `phase` does not depend on the
  model name. Other servers are not tested.
- OpenAI accepts a reasoning item with `id: null`. The typed input item writes this for a stored
  item with no `id`.

Section 5.4 uses the code `invalid_encrypted_content`. The case with
one more text part shows that `input_transformations` reports a removal. F5: the tested models accept another key
order and missing ids. The stored `arguments` string stays in the layout, because OpenAI does not
document this.

### 5.1 `store(bool)` (SMA-983)

`OpenAiModelBuilder::store(bool)`:

- Not set: neither backend sends `store`, as today.
- `store(false)` on Responses: `store: false` and the `include` value of D6.
- `store(true)` on Responses: `store: true`, no `include`.
- On Chat Completions, the value goes into the `store` field of that API. No `include`.

The rustdoc says that `previous_response_id` needs a stored response.

### 5.2 The response layout (SMA-980)

The crate exports the key as a `pub const` with the value `"openai_responses"`. One response gives
at most one part, with `call_id: None` and this `data`:

```json
{
  "v": 1,
  "origin": { "provider": "openai", "model": "gpt-6-luna" },
  "items": [
    { "type": "reasoning", "item": { "id": "rs_1", "summary": [], "encrypted_content": "..." } },
    { "type": "message", "id": "msg_1", "phase": "commentary", "chars": 42 },
    { "type": "call", "id": "fc_1", "call_id": "call_9", "arguments": "{\"b\": 1, \"a\": 2}" },
    { "type": "other" }
  ]
}
```

- `origin` is the provider name and the model name of the builder.
- `chars` is the number of Unicode scalar values in the output text and refusal text of the done
  item. The deltas are not counted.
- `other` marks an item of a type that Helikon does not know, a malformed item, or a function call
  that did not complete. It keeps the position only.
- The `id` values are always stored. The replay does not send the `id` of a message or a call.
- `arguments` is the exact string of the vendor (F5, F7).

**Capture.**

1. The translator reads each `response.output_item.done` event as raw JSON, before the pre-pass
   removes unread items. It keeps the items in `output_index` order.
2. For each `output_index` with no `output_item.done` event, it reads the item from
   `response.output` of the terminal event.
3. It emits one `ModelEvent::ProviderData` before `Usage` and `Finish`, on `response.completed`
   and `response.incomplete`.
4. It emits nothing if the response has no reasoning item and no `phase`. So the history of a model
   without reasoning does not change.
5. It does not store a function call whose `status` is not absent or `completed`, as the call
   emission does today.
6. Capture never ends the stream with an error. An item with a wrong shape is not stored, with a
   debug line that holds the item type only. An unknown `phase` value is stored as no `phase`.
7. A malformed item, an item with no string `type`, and a function call that did not complete
   become `other`. So they keep their position, and the terminal event does not replace them.

**Replay.** `to_responses_input` treats an assistant message with a layout part, and the tool calls
that directly follow it, as one group. Tool calls nested in the message (`ToolUse`) are calls of the
group too. It emits the items in layout order:

- **Message.** If the sum of all `chars` is equal to the length of the text of the group, each entry
  gets its slice of the text and its `phase`. If not, the first message entry gets the full text and
  its `phase`, and the other message entries are left out. If the group has text and the layout has
  no message entry, the text goes first. An entry with `chars: 0` is left out. A message has its
  `phase` only if the provider name of `origin` is equal to the provider name of this model. The
  model name does not matter for `phase` (section 5.0).
- **Call.** The entry gives the tool call of the group with that `call_id`. If the stored
  `arguments` string parses to the same JSON value as the arguments of the call, the request has the
  stored string. If not, it has the serialized arguments, as today. An entry with no call in the
  group is left out. Each call is used one time, also if two entries have the same `call_id`. A call
  with no entry goes after all entries.
- **Reasoning.** The request has the item only if all of these are true:
  - `origin` is equal to the provider name and model name of this model (D5).
  - The item has the shape of a reasoning input item.
  - The item has `encrypted_content`, or the builder does not have `store(false)`.
  - The next entry in the layout that is not reasoning is in the request. So a reasoning item is
    left out if nothing follows it, or if an `other` entry or a left-out entry follows it.

The translator converts each group to the typed input items before it uses it. If this fails, or if
`data` has an unknown `v` or a wrong shape, that group goes out as today, and the translator writes
one DEBUG line with a fixed text. A layout never makes a
request fail (F11). If a request
has `previous_response_id`, the translator ignores all layouts, because the vendor has the items.
With more than one layout part in a message, the first one counts.

The Chat backend and the other providers ignore the part, as the core contract says.

A user of the crate who does not set `store` also gets the replay. This is the purpose of SMA-980.

### 5.3 The in-band error frame of the gateway

After a transport fault in the stream, the Paigasus gateway sends this on `/v1/responses`:
`{"type":"error","code":"upstream-error","message":"upstream stream error","param":null}`. The typed
event needs a `sequence_number`, and this frame has none. So the parse fails, and Helikon gives `Other`.
On Chat Completions the same fault gives `Unavailable`. So a caller puts the same fault in two
different error classes.

The release reads an `error` event from the raw JSON before the typed parse, as the Chat backend
does. It then maps the in-band code `upstream-error` to `Unavailable`. HTTP answers do not change.

### 5.4 A refused reasoning item

The Responses backend sends the request one more time with no reasoning items in these two cases:

- The HTTP answer is 400 with the code `invalid_encrypted_content`, and the request had reasoning
  items.
- The HTTP answer is 400, 404 or 422 with any code, and the request had a reasoning item without
  `encrypted_content`. A server that is not OpenAI can return reasoning without encrypted content
  and refuse it in the next request. Inside a tool loop, the user cannot remove the item. A 404 is
  also the expected answer after OpenAI deletes the stored response. A deletion was not tested. An
  answer with these statuses for another reason also gives one more request.

It logs one
WARN line with no vendor text. If the second request also fails, that error counts. The vendor text
of the first answer is in no error, because it can quote the encrypted content.

### 5.5 Removed reasoning items

The terminal event can have `input_transformations`. The translator counts the entries and logs one
line at info level with the count and the model name. Without it, an operator cannot see that the
vendor removes the reasoning.

### 5.6 Docs in Helikon

The crate README, the book pages that say that OpenAI stores the conversations, and the rustdoc
get the new option and the replay rule.

## 6. Tests (what must be proven)

Wire tests on the request body and fixture streams:

- `store` not set, `false` and `true`, on both backends.
- The spike of section 5.0, with its results in this document.
- A two-turn tool run: the second body has the reasoning item directly before its call.
- Order: `reasoning, call_b, reasoning, call_a` goes back in this order, although core sorts the calls.
- Two messages with different `phase` values go back as two messages.
- Each fallback: other text length, missing call, unlisted call, changed arguments, unknown `v`,
  wrong shape, trailing reasoning, other origin, no encrypted content with `store(false)`,
  `previous_response_id`.
- After a JSON round trip with sorted keys, the body has the exact `arguments` string.
- An unknown `phase`, an `other` entry, two entries with one `call_id`, and `chars: 0`.
- A stream with one malformed and one good reasoning item completes, and the part has the good one.
- A response with no reasoning and no `phase` gives no part. The same fixture with a reasoning item
  gives one.
- The exact bytes of the gateway frame give `Unavailable`. The test has no `sequence_number`.
- `invalid_encrypted_content`: the second body has no reasoning item. There are at most two requests.
  The error and the logs do not have the vendor text.
- A run that captures and replays a known marker string shows the marker in the request body, and in
  no log line at any level.
- Live (`--ignored`, needs a key): a tool run with at least two tool turns, `store(false)`, on a
  GPT-6 model. The test checks that the raw response shows no removed item in
  `input_transformations`. This answers F5 for the tested model. If a GPT-6.2 or later model is
  available, the test runs on it too.

## 7. Delivery

One PR for SMA-983 and SMA-980. The two change the same request code, and `store(false)` is not
useful for tools without the replay. The names of the internal types, and how the crate divides the
capture and the replay into modules, are the choice of the builder.
