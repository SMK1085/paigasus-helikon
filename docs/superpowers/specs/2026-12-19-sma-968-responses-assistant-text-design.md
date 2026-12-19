# SMA-968: send assistant text to the Responses API as a plain string

- Issue: SMA-968
- Related: SMA-956 (the live runs that found this defect)
- Status: approved by Sven on 2026-12-19

## 1. Problem

`OpenAiModel::responses` fails when the request history holds an assistant
message with text. The error is `data did not match any variant of untagged enum
InputItem`. The request does not reach OpenAI. So these runs fail:

- the finalizing turn of an agent with an output type (live: 0 of 6 passed);
- each request that replays an earlier text answer, for example the second turn of a session.

`OpenAiModel::chat` uses a different translator and is not affected.

## 2. Cause

`to_responses_input` (`translate/request.rs`) writes the text as a list with one
`output_text` part. `build_request` (`backend/responses.rs`) then parses the JSON
into the `async-openai` 0.43 type `InputItem`. A scratch program gave these results
for an assistant message (2026-12-19):

| `content` | Parses |
|---|---|
| `[{"type":"output_text","text":"a"}]` (today) | no |
| the same part with `"annotations": []` | no |
| `"a"` (plain string) | yes, and it serializes to the same JSON |
| `""` (empty string) | yes |

The system, user, `function_call` and `function_call_output` forms that the
translator writes all parse.

The unit tests compare only the JSON of the translator. They do not do the parse
step, so they did not find the defect.

## 3. Approaches

1. **Plain string in `content` (recommended).** It uses the variant that
   `async-openai` documents for earlier assistant answers. The issue reports direct
   requests for both forms: the API accepted the current list and the plain string.
   The text parts become one string.
2. **A full `OutputMessage` with `id`, `status` and `annotations`.** It keeps the
   separate parts. But core does not store the item id, so we must invent one. The
   API can reject an invented id. Not selected.
3. **Send raw JSON and do not parse it into `async-openai` types.** It keeps the
   current shape, and the code change is small. But it loses the typed check of the
   input items. A wrong item then fails at the API and not in our tests. Not
   selected.

## 4. Design

### 4.1 Translator

Only the `Item::AssistantMessage` arm of `to_responses_input` changes:

- Join the `Text` parts with the existing helper `text_of`. It puts `\n` between
  the parts. The Chat translator uses the same rule.
- If the joined text is not empty, write
  `{"type": "message", "role": "assistant", "content": <text>}`.
- If the joined text is empty, write no message. Today, an assistant message with
  only an empty text part writes a message, and that request fails.
- The hoist of nested `ToolUse` parts to `function_call` items does not change. The
  message stays before the calls.
- Other parts (reasoning, images, provider data) are dropped, as today.

`build_request` does not change. Update the doc comment of `to_responses_input`,
because it says that all roles use a list of parts.

### 4.2 Tests in the normal test run

- `translate/request.rs`: `assistant_text_emits_output_text_part` becomes a test of
  the string form. `tool_result_then_user_message_request_shape` gets the new
  shape. New cases: two text parts join with `\n`; an empty text writes no message,
  and its tool calls stay. A test helper calls `to_responses_input` and also parses
  the result into `Vec<InputItem>`. Each Responses test in this file uses it, so a
  later translator test cannot miss the parse step.
- `backend/responses.rs`: new tests call `build_request` and compare the serialized
  `input`:
  - user, assistant text, user;
  - an assistant message with text and a nested `ToolUse`, then the tool result;
  - an assistant text, a separate `Item::ToolCall`, then the tool result;
  - one history with each item and part kind that the translator writes (system,
    user text, user image, assistant text, call, result). The typed image part
    serializes with an extra `"detail": "auto"`. The code of `main` sends it too.
- `tests/responses_wire.rs`: one test sends a history with an assistant text through
  `Model::invoke` and checks the body that the mock server receives.

The `build_request` tests must fail on the old code. The implementer runs them
before the fix and records the error.

### 4.3 Live tests (`tests/live.rs`, ignored by default)

- `agent_with_output_type_finalizes` runs on Chat and on Responses, each with and
  without a tool round. Remove the note that excludes Responses.
- New test `responses_two_user_turns`: two agent runs share one `MemorySession`
  through `TokioRunner`. The first user message gives a fact (a savings target of
  250 EUR). The second asks for it. The answer must hold `250`.
  Both runs use the same `Arc<MemorySession>`.
- New test `responses_replays_text_with_tool_call`: a fixed history with an
  assistant text plus a tool call and its result. Only the assistant text holds a
  reference number. The last user message asks for it, and the answer must hold it.
  This proves that the text reaches the model.

The live tests need `OPENAI_API_KEY`. The test functions return early without it, so
a pass without the key proves nothing. The PR must report the number of real runs.
Do not merge before these three tests pass on Responses with a real key.

### 4.4 Documentation

- Core changelog, `[Unreleased]`: correct the sentence that says the Responses
  backend still fails on this turn. It must say that the backend needs the
  `paigasus-helikon-providers-openai` release with SMA-968.
- Provider changelog, `[Unreleased]`: add upgrade notes for the fix, the join rule and
  the empty-text rule.
- The mdBook and the README files do not describe this shape, so they do not change.
- The SMA-956 spec is a record of that date, so it does not change.

## 5. Release

This is a `fix`. No public API changes and no version is bumped by hand.

Release PR #500 is open and moves the wrong core note into the `0.9.8` section.
Merge this PR before PR #500. Then release-plz makes the release PR again with the
correct note. If PR #500 merges first, correct the note in the `0.9.8` section
instead. The core edit then causes one more core patch release and the patch
cascade to its dependents. PR #500 also adds a `0.6.9` section to the provider
changelog, so a merge conflict occurs there. Keep the SMA-968 notes under
`[Unreleased]`, above the `0.6.9` section.

## 6. Out of scope

- The `phase` field of assistant messages. Core does not store it.
- Replay of reasoning items on the Responses backend.
- The typed `refusal` part. The backend stores a refusal as normal text, so this fix
  replays it as normal text.
