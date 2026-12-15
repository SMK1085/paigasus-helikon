# SMA-880: an incomplete Responses turn never runs its tool calls

Status: design (short form), approved 2026-12-15; revised after the spec
challenge on 2026-12-15.
Linear: SMA-880. Related: SMA-864, SMA-870, SMA-878. Follow-up: SMA-945.

## 1. Intent

The OpenAI Responses backend sends `response.incomplete` when the response did
not end normally. A cut turn can hold a tool call whose arguments parse but are
not complete. The agent loop must not run such a call.

Today the backend maps an `incomplete_details.reason` other than
`max_output_tokens` and `content_filter` to `Finish(Other(reason))`. The loop
runs tool calls under `Other(_)`. It refuses them only under `Length`,
`ContentFilter` and `MalformedOutput(_)` (SMA-878 spec §5). So an incomplete
turn with such a reason runs its tool calls.

The ticket's acceptance criterion is: "An `incomplete` response never lets its
tool calls run, whatever the reason."

## 2. What the code does today

File: `crates/paigasus-helikon-providers-openai/src/backend/responses.rs`.

- The `ResponseStreamEvent::ResponseIncomplete` arm of `consume_inner` reads
  `incomplete_details.reason` and calls `terminal_events(usage, status, reason,
  !item_to_call.is_empty())`.
- `terminal_events` maps a `Some(reason)`: `"max_output_tokens"` → `Length`,
  `"content_filter"` → `ContentFilter`, any other string → `Other(reason)`.
- With `incomplete_details: null`, it maps from `response.status`.
  `Status::Incomplete` gives `Length`. `Failed`, `Cancelled`, `Queued` and
  `InProgress` give `Other(..)`. `Completed` gives `ToolCalls` when
  `item_to_call` is not empty, else `Stop`. So an incomplete event with a null
  reason and an unexpected status also lets its tool calls run. The
  `Completed` case is the worst: it reports `ToolCalls`.
- `async-openai` 0.43 keeps `IncompleteDetails::reason` as a required
  `String`. A malformed `incomplete_details` (`{}` or `"reason": null`) fails
  the parse, and the stream ends with `Err`. That fails closed and is not in
  scope.
- No non-streaming path exists (`providers-openai/src/model.rs`), and no other
  crate uses this translator.

### 2.1 Reason values

The SMA-864 sweep (OpenAI Responses reference, read 2026-11-27, spec
`2026-11-26-sma-864-no-tool-calls-after-length-design.md` §10.1) lists four
documented values. **This spec replaces the SMA-864 §10.1 rows for OpenAI
Responses.**

| Value | Old mapping | New mapping | Reason |
|---|---|---|---|
| `max_output_tokens` | `Length` | `Length` | No change. |
| `content_filter` | `ContentFilter` | `ContentFilter` | No change. |
| `max_messages` | `Other("max_messages")` | `Length` | Documented with no definition. The response did not end normally, so fail closed. |
| `steered` | `Other("steered")` | `Length` | Stops after a client steer event. This SDK sends only `POST /responses` with SSE and no steer events, so it cannot receive this value. If it does, fail closed. |
| any other value | `Other(value)` | `Length` | Unknown. Fail closed. |
| null, status `incomplete` | `Length` | `Length` | No change. |
| null, status `completed` | `ToolCalls` or `Stop` | `Length` | The event says incomplete. Fail closed. |
| null, status `failed`, `cancelled`, `queued`, `in_progress` | `Other(status)` | `Length` | Same. |

Core (no change): `loop_state.rs` refuses tool calls under `Length` and
`ContentFilter` with `AgentError::ToolCallsNotRun`. A text-only turn under
`Length` and under `Other(_)` gives the same loop result. This includes the
structured-output finalizing and repair turns, max-turns, the events (no
`AgentEvent` or span carries the finish reason) and the evals (the script
vocabulary feeds only the mock models). The challenger checked these paths.

## 3. Goals

- G1. A `response.incomplete` event never gives a `Finish` reason under which
  the loop runs tool calls. This holds for every `incomplete_details.reason`
  value, for a null `incomplete_details`, and for every `status` value.
- G2. Tests pin the unknown-reason case and the null-reason case for every
  `status` value.
- G3. An operator can still see a reason that is not `max_output_tokens` or
  `content_filter`, through a WARN log line.

## 4. Non-goals

- No new `FinishReason` variant. No change to core, to `AgentError`, or to the
  loop rule. (SMA-878 spec §7 excludes a new variant.)
- No change to `response.completed` handling. `response.completed` with
  status `failed` or `cancelled` and a tool call gives `Other(..)`, and the
  tool call runs. This is the same class of gap, but it is a different event.
  Follow-up: SMA-945.
- The incomplete arm does no `response.output` sweep, unlike the completed
  arm. A call that only `response.output` holds is dropped. This is behaviour
  from before this change. A dropped call cannot run, so it does not affect G1.
- No change to the Chat Completions backend or to other providers.
- No change to a text-only incomplete turn: it is accepted before and after.

## 5. Approaches

1. **Every reason except `content_filter`, and a missing reason → `Length`
   (chosen).** The loop already refuses tool calls under `Length`. The
   null-reason path with `Status::Incomplete` already gives `Length`. The book
   says "A cut turn must be `FinishReason::Length`"
   (`docs/book/src/concepts/model-providers.md`). A text-only turn keeps its
   current result.
   Cost: `Length` now has two meanings. The core rustdoc says "Hit the model's
   max-output-tokens limit", and the advice "raise `max_tokens`" is wrong for
   `max_messages` or an unknown reason. The raw reason is no longer in
   `ModelTurn.finish_reason`. The WARN line (§6) is the only place where it
   stays.
2. **Unknown reason → `MalformedOutput(reason)`.** Rejected. The meaning is
   wrong, and a text-only incomplete turn would then fail with
   `MalformedModelTurn`.
3. **New variant, for example `Incomplete(String)`.** Rejected. It changes
   core, the loop, the Temporal transition and every `match` on
   `FinishReason` for one provider's edge case.

## 6. Design

- Add a pure helper in `responses.rs`, for example
  `fn incomplete_finish(reason: Option<&str>, status: Status) -> FinishReason`,
  that implements the §2.1 table. The `ResponseIncomplete` arm uses it. The
  arm no longer reads `item_to_call` or chooses the reason from `status`.
- `terminal_events` stays the sole constructor of `Usage` and keeps its
  `Usage`-then-`Finish` invariant (SMA-522). The builder chooses how the arm
  passes the resolved reason into it. The `ResponseCompleted` arm and its
  status mapping do not change.
- **Log rule.** Log one `tracing::warn!` on target
  `paigasus::openai::responses` in these cases only:
  - a `Some(reason)` other than `max_output_tokens` and `content_filter`: the
    field is `reason = %SafeType::new(raw)`;
  - `None` with a status other than `incomplete`: the field is the `status`
    (an enum, safe to log).

  The message is fixed text, for example "response.incomplete with an
  unexpected reason; reporting Length". `SafeType` applies the crate's
  `^[a-z0-9_.]{1,64}$` rule and gives `invalid` for any other string, as for
  event and item types (SMA-893). Do not slice or cut the raw string by hand.
  `None` with status `incomplete`, `max_output_tokens` and `content_filter`
  log no WARN, as today.
- **Docs that change.** Update every doc and message that describes the old
  mapping or says the incomplete arm reads `item_to_call`:
  - the module doc (`responses.rs` about lines 368-371);
  - the `item_to_call` field doc (about lines 434-441);
  - the `terminal_events` doc (about lines 1249-1269);
  - the test doc at about lines 1675-1677;
  - the assertion message at about lines 1873-1878;
  - the rationale of `terminal_events_incomplete_reason_ignores_has_tool_calls`
    and `terminal_events_failed_status_ignores_has_tool_calls` (about lines
    1710-1748), if their premise changes.

## 7. Tests

- Unit (table test): `incomplete_finish` gives `Length` for
  `max_messages`, `steered`, `some_future_reason` and the empty string, and
  `ContentFilter` for `content_filter`.
- Unit (table test, through `ResponsesTranslator::consume`): for each of the
  six `Status` values, a `response.incomplete` with `incomplete_details: null`
  after an **emitted** `ToolCallDelta` (from `output_item.done`, not only
  `output_item.added`) gives `Finish(Length)`. The `completed` row fails on
  `main` with `ToolCalls`; the `failed` row fails with `Other("failed")`.
- Unit: an unknown reason after an emitted tool call gives `Finish(Length)`.
  This fails on `main` with `Other(..)`.
- Log tests, in the SMA-893 style (`test_tracing`):
  - `some_future_reason` gives one WARN that holds `some_future_reason`;
  - a reason such as `"SMA880_SENTINEL Not Safe"` gives a WARN that holds
    `invalid` and does not hold the sentinel;
  - `max_output_tokens`, `content_filter`, and `None` with status
    `incomplete` give no WARN.
- Stream test (`tests/responses_streaming.rs`): a new hand-authored fixture
  `responses_incomplete_unknown_reason.txt`. It holds a complete
  `function_call` item and a `response.incomplete` with an unknown reason. The
  test asserts a `ToolCallDelta` and a final `Finish(Length)`.
  - The fixture carries a `HAND-AUTHORED` provenance header per
    `CONTRIBUTING.md` → "Wire-format fixtures". It names
    `responses_tool_call.txt` (captured) as the source of the `function_call`
    events and `responses_incomplete_length.txt` as the source of the
    `response.incomplete` shape.
  - Add it to the fixture list of `no_responses_fixture_carries_a_done_sentinel`.
  - `.gitattributes` already pins
    `crates/paigasus-helikon-providers-openai/tests/fixtures/*.txt` to LF.
- The existing `max_output_tokens` and `content_filter` tests stay green with
  no change.
- Core already pins that `Length` refuses tool calls. No new core test.

## 8. Release

- Only `paigasus-helikon-providers-openai` changes. release-plz gives it a
  patch bump and the facade cascade. No hand bump. No breaking change, so the
  breaking-cascade guard does not apply.
- CHANGELOG under `## [Unreleased]`: a `### Fixed` line and an
  `### Upgrade notes` entry. The note says:
  - `response.incomplete` with a reason other than `max_output_tokens` and
    `content_filter`, or with no reason, now gives `Finish(Length)`. Before,
    it gave `Other(..)`, or `ToolCalls`/`Stop` for a null reason with status
    `completed`.
  - Such a turn with a tool call now fails with
    `AgentError::ToolCallsNotRun` (`AgentError::Other` with the same text on
    the Temporal runtime).
  - The raw reason is on the WARN target `paigasus::openai::responses`.
- Temporal: `transition` does not change. The change is in the `call_model`
  activity. A replay uses the recorded `Other(..)`, so no non-determinism
  occurs. A new worker records `Length`.
- Book and README: the Responses `FinishReason` mapping is not documented in
  `docs/book/src` or the crate README (checked 2026-12-15). The book already
  says a cut turn must be `Length`. Conscious call: no book or README edit.
- PR title: `fix(providers-openai): SMA-880 refuse the tool calls of every
  incomplete response`.

## 9. Left to the builder

- How the arm passes the resolved reason into `terminal_events` (§6).
- The exact warning text.
