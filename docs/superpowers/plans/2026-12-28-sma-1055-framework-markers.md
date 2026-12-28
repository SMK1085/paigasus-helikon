# SMA-1055: framework markers

Spec: SMA-1038 part 1, sections 10.3 and 10.4.

1. `core::markers`: the names, the version and the one switch.
2. Providers (OpenAI, Anthropic, Gemini, LiteLLM): a `User-Agent` on the default HTTP
   client only, so that a client of the app keeps its value.
3. Runs servers (Axum, actix): `info.x-paigasus-helikon-version`.
4. AgentCore: the marker document on the two AG-UI routers; the A2A extension.
5. Facade: the feature `otel` with the OpenTelemetry scope helper.
6. One test for all markers, on and off: `crates/paigasus-helikon/tests/markers*.rs`.
7. Book and READMEs.

Choices:

- `version` is the version of `paigasus-helikon-core`. A crate cannot read the version of
  the facade, which depends on it.
- `AgentCapabilities` gets no new field, because that breaks code that makes the struct.
- With the switch off, the OpenAPI title and description do not name Helikon.
- The AG-UI marker route is on by default only for `serve_agui`. A router that the app
  merges has it after `marker_route(true)`, the same rule as for `/healthz` (#553).
