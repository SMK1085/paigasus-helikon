# SMA-962: move off the retired OpenAI models

Linear: [SMA-962](https://linear.app/smaschek/issue/SMA-962). Size: a small change.

## Why

OpenAI shut down `gpt-5` and `gpt-5-mini` on 2026-12-11. A request with these
ids now gets HTTP 404 `model_not_found`. The repo still uses them in the
examples, the mdBook, the crate READMEs and the CLI documentation. A user who
copies the quickstart gets a 404.

## Facts found during the design (2026-12-20)

Source: <https://developers.openai.com/api/docs/deprecations> and the model
pages under <https://developers.openai.com/api/docs/models>.

- Already shut down: `gpt-5`, `gpt-5-mini`, `gpt-5-nano`, `o3` (2026-12-11);
  `gpt-3.5-turbo`, `o1`, `o3-mini` (2026-10-23); `o1-mini` (2025-10-27).
- Shut down on 2027-01-14: `gpt-4o`, `gpt-4o-mini`, `gpt-4.1`, `gpt-4.1-mini`.
  OpenAI names `gpt-6-luna` as their replacement.
- Deprecated: `gpt-5.4-nano` (shutdown 2027-04-01).
- Current models: `gpt-6.3-astra`, `gpt-6.2-sol`, `gpt-6.1-terra`,
  `gpt-6-luna`. Not deprecated: `gpt-5.4`, `gpt-5.4-mini`, `gpt-5.5`.
- The GPT-6 models limit tool calls on Chat Completions. `gpt-6-luna`
  permits them there only with `reasoning_effort: "none"`. The chat backend
  does not send that setting. Sol, Terra and Astra need the Responses API for
  tool calls.
- The docs say that a client must send back the reasoning items with the tool
  outputs. The Responses backend does not do this.

- The Responses API stores each response when the request does not set
  `store` (default `true`). Chat Completions does not (default `false`). The
  Responses backend does not set `store`. This default comes from the API
  reference and was not fetched again on 2026-12-20.
- async-openai reads `OPENAI_BASE_URL` when the builder has no `base_url`. So
  any program built on the openai crate, including the CLI, can talk to an
  OpenAI-compatible server. Many such servers (vLLM, Ollama, LiteLLM) serve
  only Chat Completions.

A live run on 2026-12-20 tested the Responses backend on `gpt-6-luna`. The
five Responses tests in `tests/live.rs` passed: smoke, forced zero-argument
tool call, agent run with an output type (tool and no tool), two session
turns, and a replayed tool call. Thus the missing reasoning items do not cause
an error. The run does not show whether the answers are less good without them.

## Goals

- Each example, book page, crate README and live test uses a model that the
  API accepts after 2027-01-14.
- The capability table of the openai crate knows the current models.

## Non-goals

- Captured fixtures keep their recorded model. The conformance fixtures and
  the provenance comments that name `gpt-5-mini` do not change.
- Specs, plans and probe records under `docs/superpowers` do not change.
- Offline tests against a mock server keep their model ids, because they send
  nothing to OpenAI. The exception is a test that reads the capability table
  (see below).
- No change to `paigasus-helikon-core`. Two core doc comments name `gpt-4o`
  and `o1/o3/gpt-5` as examples. A change in `core/src` releases core again
  and all crates that depend on it, so these comments stay.
- No GPT-6 tool support on Chat Completions (`reasoning_effort`). This is a
  follow-up issue.
- No replay of reasoning items in the Responses backend. This is a follow-up
  issue.

## Approaches

1. Keep `OpenAiModel::chat` and use `gpt-5.4-mini`. Only the id changes. It
   is not the newest model, so a later change is necessary.
2. **Chosen by Sven:** move the examples to
   `OpenAiModel::responses("gpt-6-luna")`. It is the current, cheapest model
   and the named replacement. The Responses API is the path that OpenAI
   recommends for tools. Each example changes its backend.
3. Mix the two: examples on `chat` with `gpt-5.4-mini`, live Responses tests
   on `gpt-6-luna`.

## Consequences of approach 2 that the comparison did not show

- **Data retention (accepted by Sven at Gate 1).** OpenAI stores each conversation that an example, the
  quickstart or the CLI sends through the Responses backend, because `store`
  defaults to `true`. The examples send personal-finance text, and
  `explore_sandbox` sends files from the current directory. This design does
  not force `store: false`, because `previous_response_id` needs a stored
  response. The book and the openai README say this in one sentence. A
  follow-up adds a `store(bool)` builder option.
- **OpenAI-compatible servers.** A user who copies an example and adds
  `.base_url(...)` gets requests to `/responses`. The note in the book and the
  openai README says that `chat(id)` is the constructor for such servers.

## Design

### Examples, READMEs and the book

Each `OpenAiModel::chat("gpt-5-mini")` and `OpenAiModel::chat("gpt-5")` in
user-facing code becomes `OpenAiModel::responses("gpt-6-luna")`:

- `crates/paigasus-helikon/examples/*.rs` (5 files) and the doc-comment notes
  that name the model id.
- `crates/paigasus-helikon-tools/examples/*.rs` (2 files).
- `crates/paigasus-helikon/README.md`. This README is compiled as a doctest,
  so the fence type must stay as it is.
- `crates/paigasus-helikon-providers-openai/README.md` and the `lib.rs` crate
  doc example (`OpenAiModel::chat("gpt-4o")`).
- `docs/book/src`: `introduction.md`, `getting-started/quickstart.md`,
  `concepts/agent-loop.md`, `concepts/multi-agent-patterns.md`,
  `concepts/model-providers.md` (including the `"gpt-4o"` comment) and
  `reference/cli.md`.

Where a page shows how to build a model, it also says in one sentence that
`OpenAiModel::chat(id)` selects Chat Completions. The section in
`model-providers.md` and the openai crate README get a short note with three
facts: GPT-6 models need the Responses API for tool calls; `chat(id)` is the
constructor to use with `base_url` for OpenAI-compatible servers; the
Responses API stores responses by default.

The LiteLLM README and crate doc use `fallbacks(["gpt-4o-mini"])`. LiteLLM
uses Chat Completions, where `gpt-6-luna` cannot call tools with our
settings. This becomes `fallbacks(["gpt-5.4-mini"])`.

### The CLI

`build_model` in `crates/paigasus-helikon-cli/src/model.rs` builds
`OpenAiModel::chat(id)` for `provider = "openai"`. Without a change, a CLI
agent with tools on a GPT-6 model fails. But a CLI user can set
`OPENAI_BASE_URL` to a server that serves only Chat Completions, and a plain
switch breaks that setup without a warning.

**Decided by Sven at Gate 1 (2026-12-20):** a plain switch.
`build_model` builds `OpenAiModel::responses(id)`. The CLI gets no `api` key.
A CLI user with `OPENAI_BASE_URL` set to a chat-only server loses that setup.
The CLI README, `docs/book/src/reference/cli.md` and the commit body say
this.

- The `CliModel::OpenAi` doc ("Chat Completions backend") and the
  `ModelDef::Openai` doc change.
- The sidecar examples use `gpt-6-luna`. The sidecar parse test uses
  `gpt-6-luna`.
- A new test builds `ModelDef::Openai { id: "gpt-6-luna" }` with a dummy key
  and asserts `capabilities().server_managed_state`, which is true only on
  the Responses backend. The builder reads `OPENAI_API_KEY`, so the test
  holds an environment lock or runs in its own test binary.

### The capability table

`crates/paigasus-helikon-providers-openai/src/capabilities.rs`:

- Add `gpt-5.4`, `gpt-5.4-mini`, `gpt-5.5`, `gpt-6-luna`, `gpt-6.1-terra`,
  `gpt-6.2-sol` and `gpt-6.3-astra`. Each gets streaming, tools, structured
  output, server-managed state, reasoning, vision and prompt caching. The
  model pages list these features. `reasoning` follows the existing rows for
  reasoning models (`o3`, `gpt-5`).
- Parallel tool calls only for `gpt-5.4-mini` and `gpt-5.5`. The SMA-958
  probes saw parallel calls from these two models. For the other new ids no
  evidence exists, and the crate rule is to leave the flag off when it is
  unknown.
- The flags are not live-verified. No code outside the tests reads them.
- `mask_for_backend` gets a model-family rule. For an id that starts with
  `gpt-6`, `Backend::Chat` also clears `tools` and `parallel_tool_calls`,
  because GPT-6 tool calls on Chat Completions fail with our settings. The
  mask then takes the model id.
- Remove the entries that are shut down: `gpt-5`, `o1`, `o1-mini`, `o3`,
  `o3-mini` and `gpt-3.5-turbo`. A lookup of these ids then gives the
  conservative defaults.
- Keep `gpt-4o`, `gpt-4o-mini`, `gpt-4.1` and `gpt-4.1-mini` until their
  shutdown on 2027-01-14. A follow-up issue removes them.
- Do not add `gpt-5.4-nano`, because it is deprecated.
- Update the table tests. The prompt-caching test lists the new ids. The
  `gpt-3.5-turbo` assertion goes away. A per-row test checks the full flag
  set of each new id. A retired-id test checks that `gpt-5`, `o1`, `o1-mini`,
  `o3`, `o3-mini` and `gpt-3.5-turbo` have no row and get the conservative
  defaults. A mask test checks that `gpt-6-luna` on chat has no `tools` and
  that `gpt-5.4-mini` on chat keeps `tools`. These follow the Anthropic table
  tests.
- The builder tests `responses_backend_preserves_reasoning_and_server_state_for_o3`
  and `chat_backend_masks_reasoning_for_o3` read the table for `o3`. They
  change to `gpt-6-luna` and get new names. The chat test also asserts
  `!tools`.
- `lookup` matches the exact id, so a dated snapshot id gets the
  conservative defaults. This does not change here.

### The live tests

`crates/paigasus-helikon-providers-openai/tests/live.rs`:

- The Responses tests use `gpt-6-luna`.
- The chat tests use `gpt-5.4-mini`. `gpt-4o-mini` stops on 2027-01-14, and
  `gpt-6-luna` cannot call tools on Chat Completions with our settings. The
  SMA-958 probes ran `gpt-5.4-mini` on Chat Completions with tools.
- `agent_with_output_type_finalizes` takes the model id per backend.
- The cost comment ("~$0.001 per run") changes, because reasoning models use
  more tokens.

### Follow-up issues (filed in Linear, not done here)

1. Send `reasoning_effort` on the chat backend. This lets `gpt-6-luna` call
   tools on Chat Completions with effort `none`. Sol, Terra and Astra still
   need the Responses API.
2. Send back reasoning items in the Responses backend, as the OpenAI docs ask.
3. Remove `gpt-4o`, `gpt-4o-mini`, `gpt-4.1` and `gpt-4.1-mini` from the table
   and its tests after 2027-01-14.
4. A `store(bool)` option on the openai builder.

## Verification

- `cargo test --workspace --all-features`, `cargo clippy`, `cargo fmt` and the
  docs gate.
- `mdbook build docs/book` and `scripts/check-book-sync.sh`.
- This grep gives no hit:
  `git grep -nE 'gpt-5-mini|"gpt-5"|gpt-4o|gpt-4\.1|"o[13]' -- docs/book/src 'crates/*/README.md' 'crates/*/examples' crates/paigasus-helikon-cli/src crates/paigasus-helikon-providers-openai/src/lib.rs crates/paigasus-helikon-providers-litellm/src/lib.rs`.
- Sven runs the live tests with the key:
  `cargo test -p paigasus-helikon-providers-openai --test live -- --ignored --nocapture`.
  The `[live]` lines must appear.
- Sven runs `budget_assistant_openai`, `multi_agent_triage` and
  `streaming_console` against the real API. The live tests do not cover
  handoffs or agents as tools on the Responses backend.
- Sven runs one CLI agent with `provider = "openai"` and a tool.

## Release impact

No public item changes. `KNOWN_MODELS`, `lookup` and `mask_for_backend` are
`pub(crate)`. cargo-semver-checks finds no break, and the PR changes no
version, so the breaking-cascade guard does not fire. release-plz releases
patch versions of `providers-openai`, `providers-litellm`, `tools`, `cli` and
the facade. Two behaviour changes go into the PR body: `capabilities()` for
the removed ids, and the CLI default backend. The squash merge keeps only the
PR title, so the release-plz CHANGELOGs do not show them unless they are added
by hand to the release PR.

## Left to the builder

- The exact wording of the one-sentence notes in the book.
- Whether a doc comment that names a model as an example names `gpt-6-luna`
  or no model.
- Book prose must not put a number before "backends" (`check-book-sync.sh`
  rule D). "Both backends" passes the script, but needs a review by hand.
