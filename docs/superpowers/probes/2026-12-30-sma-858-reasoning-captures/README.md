# SMA-858 reasoning captures

This folder records the live Bedrock calls for the SMA-858 design,
`docs/superpowers/specs/2026-12-30-sma-858-reasoning-captures-design.md`.

All calls used `eu.anthropic.claude-haiku-5-5`, `eu-central-1` and the profile
`maip-dev-admin` on 2026-12-30. The script was
`docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py`. Each run
also made one smoke call, so nine calls went out in total.

| Request | Thinking fields | Runs | Result |
| --- | --- | --- | --- |
| `requests/adaptive_summarized.json` | `adaptive`, `display: summarized` | 2 | HTTP 200, text and a call, no reasoning |
| `requests/enabled.json` | `enabled`, `budget_tokens: 2048` | 2 | HTTP 400, `thinking.type.enabled` is not supported |
| the fixture request (below) | `adaptive`, `display: summarized`, effort `max`, a prompt with a puzzle | 2 | HTTP 200, reasoning, text and a call |

The fixture request is
`tests/provider-stream-conformance/fixtures/bedrock/reasoning_text_tool_call.request.json`.
Run 1 of that request (11:05:13 UTC) is the fixture. Run 2 has the same shape with 53 frames
and is not committed.

`shape.py` prints the events of each `.raw` file. It masks the signature.
