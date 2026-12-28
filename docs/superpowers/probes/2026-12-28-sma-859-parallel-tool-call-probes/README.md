# SMA-859 parallel tool-call probes

This folder records the probes for the SMA-859 design,
`docs/superpowers/specs/2026-12-28-sma-859-parallel-tool-call-captures-design.md`.
Each parallel probe asks one question: do the arguments of two calls interleave
on the wire?

**Result: no.** In each of the 12 parallel probes, the first call is complete
before the second call starts.

Sven ran `capture.sh` on 2026-12-28. A first run captured the Anthropic and
OpenAI probes and skipped Bedrock, because the AWS session was expired. The
second run made all 14 captures again and replaced the files of the first run.
The table shows the second run only.

## Files

- `capture.sh`: sends the 14 requests. It reads the keys from the `.env` file of
  the main checkout and the AWS profile. It prints no key.
- `make_requests.py`: writes the request bodies in `requests/`.
- `summ.py`: prints the shape of each raw body. An optional argument selects the
  probes by name. It needs Python 3.12 or later, because an f-string has a
  backslash in its expression.
- `out/`: the results. Git ignores it. The selected bodies are fixtures under
  `tests/provider-stream-conformance/fixtures/`.

## Probes

The endpoints are `https://api.anthropic.com/v1/messages`,
`https://api.openai.com/v1/chat/completions`, `https://api.openai.com/v1/responses`
and
`https://bedrock-runtime.eu-central-1.amazonaws.com/model/eu.anthropic.claude-haiku-5-5/converse-stream`.
The model column is the first `model` value in the body.

| Probe | Model on the wire | UTC time | HTTP | Bytes | SHA-256 | Fixture |
| --- | --- | --- | --- | --- | --- | --- |
| `anthropic_parallel_1` | `claude-haiku-5-5` | 2026-12-28T19:55:04Z | 200 | 2637 | `4734abe9376f5862b7b8d7058bd8017442eefc9d57a12b28e8151555d5745b0a` | `anthropic/parallel_tool_calls.raw` |
| `anthropic_parallel_2` | `claude-haiku-5-5` | 2026-12-28T19:55:05Z | 200 | 2668 | `7ad201fa2a64734066249658f05e53b0856d352ef7dcc94542e9b1fde7296c73` | not committed |
| `anthropic_parallel_3` | `claude-haiku-5-5` | 2026-12-28T19:55:06Z | 200 | 2649 | `4325fc67d0cca0c42d20ef22590abd6e55497fe9566d6e8b7968d87ebae1fac2` | not committed |
| `anthropic_single` | `claude-haiku-5-5` | 2026-12-28T19:55:03Z | 200 | 1794 | `68d0a4e7f256859a670ebb4936dc1c394ab8bb2ed28c37d646337d7fa0d8dc72` | `anthropic/single_tool_call.raw` |
| `bedrock_parallel_1` | `eu.anthropic.claude-haiku-5-5 (in the URL)` | 2026-12-28T19:55:16Z | 200 | 3082 | `c1f7c74bd01db0b9ba57c74de46f5d310c37b49250ff15f20619a2ac32723074` | `bedrock/parallel_tool_calls.raw` |
| `bedrock_parallel_2` | `eu.anthropic.claude-haiku-5-5 (in the URL)` | 2026-12-28T19:55:18Z | 200 | 3090 | `fde82d3d8e34e153ce248d693fee29a0c624a024ac0307f2f721a261abe17d12` | not committed |
| `bedrock_parallel_3` | `eu.anthropic.claude-haiku-5-5 (in the URL)` | 2026-12-28T19:55:18Z | 200 | 3151 | `7a0e6b08f03017901658c0f190634fdaf40e102ffc99018ea08b005ae26689e6` | not committed |
| `openai_chat_parallel_1` | `gpt-5.4-mini-2026-03-17` | 2026-12-28T19:55:08Z | 200 | 4723 | `3695fb64579712be8f5c9a58d095b2fc59d80cd81b0a472ea773bebdf3fde847` | `openai_chat/parallel_tool_calls.raw` |
| `openai_chat_parallel_2` | `gpt-5.5-2026-04-23` | 2026-12-28T19:55:09Z | 200 | 4691 | `925326012f16984dc94ba41539737e39fa7557a0e4290c84f745e1ceae2e05d3` | not committed |
| `openai_chat_parallel_3` | `gpt-4.1-mini-2025-04-14` | 2026-12-28T19:55:10Z | 200 | 5091 | `41ba4b13d81f2ceb61fc38876aa80c8719b122d2d6f86081d6a9ccbf16acfd85` | not committed |
| `openai_chat_single` | `gpt-5.4-mini-2026-03-17` | 2026-12-28T19:55:07Z | 200 | 2998 | `31c44c322db37344c92b82508f59df535cd873b6a20681393cd064efd5e98283` | `openai_chat/single_tool_call.raw` |
| `openai_responses_parallel_1` | `gpt-5.4-mini-2026-03-17` | 2026-12-28T19:55:11Z | 200 | 7526 | `49446f245aa30c836d3c998c41a9d0cabdc74470ca035bd2b9d52729473be4fc` | `openai_responses/parallel_tool_calls.raw` |
| `openai_responses_parallel_2` | `gpt-5.5-2026-04-23` | 2026-12-28T19:55:12Z | 200 | 7517 | `fef44cc354f6df44dc14047dccbb4646f6840b8c6665dfa55ab5eb6a4df6e3bd` | not committed |
| `openai_responses_parallel_3` | `gpt-4.1-mini-2025-04-14` | 2026-12-28T19:55:14Z | 200 | 7381 | `2614bcab2b79d8aa76d63589855cfac120005ccdcf342e863795b46d1e9a935d` | not committed |
