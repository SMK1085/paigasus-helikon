# SMA-958 cancel-on-item probes

This folder records the probes for the SMA-958 design. The design is in
`docs/superpowers/specs/2026-12-17-sma-958-cancel-on-item-captures-design.md`.
Each probe asks one question. Does the stream give two items from one chunk?

Sven ran the scripts on 2026-12-17. The scripts read the repo `.env` file for
the API keys. The files here contain no key. The local LiteLLM master key
`sk-1234` is not a secret.

The LiteLLM probes used the LiteLLM 1.98.0 image
`ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305`.
The two config files `litellm_config.yaml` and `litellm_config_r3.yaml` set the
proxy models. The proxy alias is the model name on the wire.

## Files

- `capture.sh`, `capture2.sh`, `capture3.sh`, `capture4.sh`: the four rounds.
- `lib.sh`: the shared `capture` function.
- `summ.py`: prints the fields of each chunk of a raw body.
- `requests/`: the request body of each probe.

The scripts run from the probe folder. They read the request files in
`requests/` and write the results to `out/`. The `out/` folder is not committed.

After the run, the scripts also bind the LiteLLM proxy to 127.0.0.1 only. The probes ran with the port open on all interfaces. They also stop when the proxy does not start, and they record the curl exit status of each capture.

## Raw bodies

The raw bodies are not committed. The only exception is
`anthropic_structured_zero_props`. It is the fixture
`tests/provider-stream-conformance/fixtures/anthropic/structured_zero_props.raw`.
The table and the request files are the record of the other probes. The SHA-256
column lets a reader check a body that they capture again.

## Probes

The model column shows the `model` field of the response body. For LiteLLM, this
field is the proxy alias, so the table also names the backend. A failed request
has no model.

Only one probe gave a batch. It is `anthropic_structured_zero_props`. All other
probes gave no batch.

| Probe | Endpoint | Model on the wire | UTC time | HTTP | Bytes | SHA-256 | Result |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `anthropic_structured_json_object` | https://api.anthropic.com/v1/messages | claude-haiku-5-5 | 2026-12-17T22:29:11Z | 200 | 1972 | `1d0d27ff1c4ca3a334193b8899ad77ecc062b518723c017bfffe1047ccd807f1` | No batch: the model streams non-blank JSON |
| `anthropic_structured_zero_props` | https://api.anthropic.com/v1/messages | claude-haiku-5-5 | 2026-12-17T22:29:10Z | 200 | 1405 | `e47697ea25958199803071cb7e863d181a70e27b462dfd2350bacb16e5162b0e` | Batch at `message_stop`: `TokenDelta("{}")` then `Finish(Stop)` (the committed fixture) |
| `litellm_gemini_parallel_two_tools` | http://localhost:4000/v1/chat/completions | batch-gemini (backend `gemini/gemini-3.8-flash`) | 2026-12-17T22:29:29Z | 200 | 3450 | `74f12135005f165e16d867f13d6b9127c1049cc989af0afc756ea9d0294776bc` | No batch: one chunk per call |
| `litellm_gemini_parallel_two_zero_arg` | http://localhost:4000/v1/chat/completions | batch-gemini (backend `gemini/gemini-3.8-flash`) | 2026-12-17T22:29:26Z | 200 | 3773 | `60734eb433d031aed2f6b9fb2670461448a3d2b52ae7ac51dfa480895879ef40` | No batch: one chunk per call, name and `{}` together |
| `litellm_gemini_zero_arg_forced` | http://localhost:4000/v1/chat/completions | batch-gemini (backend `gemini/gemini-3.8-flash`) | 2026-12-17T22:29:31Z | 200 | 2903 | `d9170bb2182db2ac018b0c515472d7cf4049dfe9b5fdd8cbe16199eddf1968c1` | No batch: one chunk |
| `openai_chat_41mini_parallel_two_zero_arg` | https://api.openai.com/v1/chat/completions | gpt-4.1-mini-2025-04-14 | 2026-12-17T22:29:14Z | 200 | 2861 | `3a0cdbabafc577cde4f82af8deee6d1600d67e90dcd221c4865b61e79c19f837` | No batch: name with `""`, then `{}`, in separate chunks |
| `openai_chat_parallel_two_tools` | https://api.openai.com/v1/chat/completions | none (HTTP 404) | 2026-12-17T22:29:12Z | 404 | 252 | `12a81e0efd1cfa2ee9a23c88f0cc8af8e920e932d27d43d249532d6780bdb8d2` | No stream: the request failed |
| `openai_chat_parallel_two_zero_arg` | https://api.openai.com/v1/chat/completions | none (HTTP 404) | 2026-12-17T22:29:14Z | 404 | 252 | `12a81e0efd1cfa2ee9a23c88f0cc8af8e920e932d27d43d249532d6780bdb8d2` | No stream: the request failed |
| `openai_chat_zero_arg_auto` | https://api.openai.com/v1/chat/completions | none (HTTP 404) | 2026-12-17T22:29:14Z | 404 | 252 | `12a81e0efd1cfa2ee9a23c88f0cc8af8e920e932d27d43d249532d6780bdb8d2` | No stream: the request failed |
| `r2_litellm_gemini_reasoning_text` | http://localhost:4000/v1/chat/completions | batch-gemini (backend `gemini/gemini-3.8-flash`) | 2026-12-17T22:33:13Z | 200 | 2357 | `24c896737755247075111f06b6891bef697915b0672373c20a65247004dd7029` | No batch: text chunks only |
| `r2_litellm_gemini_reasoning_tool` | http://localhost:4000/v1/chat/completions | batch-gemini (backend `gemini/gemini-3.8-flash`) | 2026-12-17T22:33:15Z | 200 | 2250 | `ff2a7ad325d328acdca5a5a215fc8a89b05e5ae7181bc6ec28f9ce82183bb5db` | No batch: one chunk per call |
| `r2_litellm_gemini_text_then_tool` | http://localhost:4000/v1/chat/completions | batch-gemini (backend `gemini/gemini-3.8-flash`) | 2026-12-17T22:33:10Z | 200 | 3312 | `3ada15aa99be3453feba5a98e53487e0bd0e83ac74b730ed32f8453d2d284799` | No batch: text chunks, then a tool chunk |
| `r2_openai_4omini_parallel_two_tools` | https://api.openai.com/v1/chat/completions | gpt-4o-mini-2024-07-18 | 2026-12-17T22:32:50Z | 200 | 3960 | `d0fc5d71df6ffbba5e509c03f8d4cdfdcbf19afc45eea4745523a6be7f4cb456` | No batch: one field per chunk |
| `r2_openai_gpt5_parallel_two_zero_arg` | https://api.openai.com/v1/chat/completions | none (HTTP 404) | 2026-12-17T22:32:49Z | 404 | 247 | `91e4407b24f2d4081593c0d2cc37410858d996d058847d3d3193458661cecdbb` | No stream: the request failed |
| `r2_openai_gpt5_text_then_tool` | https://api.openai.com/v1/chat/completions | none (HTTP 404) | 2026-12-17T22:32:50Z | 404 | 247 | `91e4407b24f2d4081593c0d2cc37410858d996d058847d3d3193458661cecdbb` | No stream: the request failed |
| `r3_litellm_anthropic_structured_zero_props` | http://localhost:4000/v1/chat/completions | batch-anthropic (backend `anthropic/claude-haiku-5-5`) | 2026-12-17T22:39:01Z | 200 | 1028 | `c58a60c24d2950225b3cb6274188b9246f65c48b59789d2afa0bacd68bef02dc` | No batch: one `content: "{}"` chunk |
| `r3_litellm_anthropic_thinking_text` | http://localhost:4000/v1/chat/completions | none (HTTP 400) | 2026-12-17T22:38:59Z | 400 | 491 | `d4bc3d728feb512c1c32715e83e5da287cc89f8b202ec4606b8bd2634ed6f237` | No stream: the request failed |
| `r3_openai_gpt_54_mini_parallel_two_zero_arg` | https://api.openai.com/v1/chat/completions | gpt-5.4-mini-2026-03-17 | 2026-12-17T22:38:31Z | 200 | 2653 | `1de3badc11661726611e6b2aa14f4e4f4b8d355ccf9fd0abcd5739796eac63eb` | No batch: one field per chunk |
| `r3_openai_gpt_54_mini_zero_arg_forced` | https://api.openai.com/v1/chat/completions | gpt-5.4-mini-2026-03-17 | 2026-12-17T22:38:33Z | 200 | 1618 | `7ddbccc17b1bb59531a87ba1d14157fe7eb69464779670a17db343daf044f28f` | No batch: name with `""`, then `{}` |
| `r3_openai_gpt_55_parallel_two_zero_arg` | https://api.openai.com/v1/chat/completions | gpt-5.5-2026-04-23 | 2026-12-17T22:38:34Z | 200 | 2653 | `fe30341b75aa204ce322193e8a65d73ffefe6211042725572bd3d7345081637e` | No batch: one field per chunk |
| `r3_openai_gpt_55_zero_arg_forced` | https://api.openai.com/v1/chat/completions | gpt-5.5-2026-04-23 | 2026-12-17T22:38:35Z | 200 | 1618 | `99f7efcdd866e2071a14fd5c7badcbf6d107d7f331585a3c2814dd2c430971de` | No batch: name with `""`, then `{}` |
| `r4_openai_gpt_54_mini_text_only` | https://api.openai.com/v1/chat/completions | gpt-5.4-mini-2026-03-17 | 2026-12-17T22:56:31Z | 200 | 2646 | `676b1fe57a6789a398610e8e7074bd35426012ea1451b50d01687926ecffd04b` | No batch: one text part per chunk |
| `r4_openai_gpt_54_mini_text_then_tool` | https://api.openai.com/v1/chat/completions | gpt-5.4-mini-2026-03-17 | 2026-12-17T22:56:29Z | 200 | 5842 | `997a306432a515b08b4b29980aa2e9f787437095c52c3d43a719c7bd10157c75` | No batch: one text part or tool field per chunk |
| `r4_openai_gpt_55_text_only` | https://api.openai.com/v1/chat/completions | gpt-5.5-2026-04-23 | 2026-12-17T22:56:34Z | 200 | 2004 | `91b324ed08bae2744b2312e6ab52150821669481f90a96e85052ce7e9864909f` | No batch: one text part per chunk |
| `r4_openai_gpt_55_text_then_tool` | https://api.openai.com/v1/chat/completions | gpt-5.5-2026-04-23 | 2026-12-17T22:56:32Z | 200 | 6356 | `6ad6233e2192ed76e1c3ae75324e13b253bfc03967bacfedf2d9d95e3898583a` | No batch: one text part or tool field per chunk |

The `openai_chat_parallel_two_tools`, `openai_chat_parallel_two_zero_arg` and
`openai_chat_zero_arg_auto` probes used `gpt-5-mini`. The API answered HTTP 404
because the model is deprecated. The `r2_openai_gpt5_*` probes used `gpt-5`, with
the same result. The `r3_litellm_anthropic_thinking_text` probe used manual
extended thinking. LiteLLM answered HTTP 400 because the model needs
`thinking.type: adaptive`.

Usage came in its own chunk in every OpenAI and LiteLLM probe that gave a stream (HTTP 200).
