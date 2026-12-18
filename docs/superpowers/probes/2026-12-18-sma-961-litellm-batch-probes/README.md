# SMA-961 LiteLLM batch probes

This folder records the probes for the SMA-961 design. The design is in
`docs/superpowers/specs/2026-12-18-sma-961-litellm-batch-capture-design.md`.
Each probe asks one question. Does one chunk give two or more items?

The agent ran the probes on 2026-12-18. They need Docker and no API key. The
LiteLLM master key `sk-1234` is not a secret.

- LiteLLM 1.98.0:
  `ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305`
- Ollama 0.40.24:
  `ollama/ollama@sha256:f9a92abdf334d4b28a0f4549ba42b155382ed8cfb154e9a88411daa61fad8c60`

## Files

- `capture.sh`: makes the fixture capture again. It was written after the
  fixture capture, which ran the same commands by hand. One run of the script on
  2026-12-18 at 21:44:51 UTC gave the same size (26452 bytes) and the same
  two calls (names and arguments) in one chunk. It writes to `out/`, which git
  ignores. The model id check was added after that run.
- `scan.py`: finds the chunks with two or more items in `out/*.raw`.
- `sweep.py`: the search for a short stream. It calls the proxy.
- `ollama_direct.py`: calls Ollama without LiteLLM.
- `litellm_config_qwen3.yaml`: the proxy config of the `ollama06_*` and
  `ollama17_*` probes. The other probes used the config of the fixture.
- `requests/`: the request body of each probe in the table.

## Model ids

The tags can move. `ollama list` showed these ids on 2026-12-18.

| Model | Id |
| --- | --- |
| `lfm2.5-thinking:1.2b` | `95bd9d45385f` |
| `qwen3:1.7b` | `8f68893c685c` |
| `qwen3:0.6b` | `7df6b6e09427` |
| `llama3.2:1b` | `baf6a787fdff` |
| `functiongemma:270m` | `7c19b650567a` |

## How to run the other probes

No script runs them. They ran by hand. `capture.sh` removes its containers when
it ends, so run its `docker` commands by hand first, and then `ollama pull` for
each model:

- Send each file in `requests/` with the `curl` command of `capture.sh`. For the
  `ollama*` files, start the proxy with `litellm_config_qwen3.yaml`.
- Run `sweep.py` on the host.
- Run `ollama_direct.py` in the proxy container, because its host name resolves
  only on the Docker network:
  `docker exec -i sma961-litellm python - <models> < ollama_direct.py`.

## The fixture capture

`tests/provider-stream-conformance/fixtures/litellm/reasoning_parallel_tools.raw`.
Model `ollama_chat/lfm2.5-thinking:1.2b`, 2026-12-18 21:34:32 UTC, HTTP 200,
26452 bytes, 137 frames. SHA-256:
`55472fb3e3d211069bde327b3975bae58bb82f006879616731c3c17a27bcf6a0`.

A second capture has a different SHA-256, because LiteLLM makes new ids and
timestamps.

## Probes through the proxy

All probes gave HTTP 200. The time is the `created` value of the first chunk.
The frame count includes `[DONE]`. The raw bodies are not committed.

| Probe | Backend model | UTC time | Bytes | Frames | SHA-256 | Batch? |
| --- | --- | --- | --- | --- | --- | --- |
| `lfm_short` | `lfm2.5-thinking:1.2b` | 21:30:48 | 66915 | 348 | `712530e68dea755d590cec54bfbd169cd20ca37a950cf08b6fa46752857f7e0c` | Yes: two calls |
| `lfm_two_cities_nothink` | `lfm2.5-thinking:1.2b` | 21:30:51 | 40856 | 212 | `bc0161e4c4482e216e864d2031992888f8ef9633f978752a9db1f1e907449b1c` | Yes: two calls |
| `lfm_two_cities` | `lfm2.5-thinking:1.2b` | 21:30:52 | 40856 | 212 | `898e8e50ece67672cad5b72ef8b4443121fd136febabdc590c13398cd068585e` | Yes: two calls |
| `lfm_two_tools_nothink` | `lfm2.5-thinking:1.2b` | 21:30:54 | 53697 | 279 | `e4eaaad6a809c464e89812018684cd3ec26b60e8ec3d09b3b1dab80f5be18e4c` | Yes: two calls |
| `lfm_two_tools` | `lfm2.5-thinking:1.2b` | 21:30:56 | 53697 | 279 | `ada5bb9cf3c370aeb79c5673327e3edfbad04fd631dc8228b6d6dc0e32384685` | Yes: two calls |
| `ollama06_text` | `qwen3:0.6b` | 21:29:10 | 29598 | 151 | `43442bc20c0d15b9a9bbb40ff1ce2d01e10aa7b7ef748487c38993db5370baea` | No |
| `ollama06_think_text` | `qwen3:0.6b` | 21:29:11 | 29596 | 151 | `7f700a531fc3c60396e8710b9e0c74d9ebb25dc8166c5291f5a8e08ddbe8a334` | No |
| `ollama06_think_two_tools` | `qwen3:0.6b` | 21:29:13 | 21334 | 107 | `7f6c78d5f3b0000096d550d26c09ff30353930c53cdb7593838e1375b9c14080` | No |
| `ollama06_two_tools` | `qwen3:0.6b` | 21:29:13 | 18372 | 92 | `a2e61998bf9723e3e29394aa0b0f23eec4e700d126ac54a2a70918c69106aa74` | No |
| `ollama17_text` | `qwen3:1.7b` | 21:29:15 | 24947 | 131 | `0822b18055bfc88d5298ab7b213be0438a0a684db9b4abf08086e70bbcffc824` | No |
| `ollama17_think_text` | `qwen3:1.7b` | 21:29:17 | 36040 | 189 | `3384358e6786bb73f0668517724d6e58990c5375e5ba09a156d12d69fbeb3df2` | No |
| `ollama17_think_two_tools` | `qwen3:1.7b` | 21:29:20 | 32595 | 169 | `6a4994d3003a7e113bceeb02b30858aa6ca230561c83b9b6e515d54287d5b0b8` | No |
| `ollama17_two_tools` | `qwen3:1.7b` | 21:29:22 | 54558 | 284 | `959113a982c19e49f73ffda81229bf7540752e5b547dac0b3e63ece8e07e1dc5` | No |

`sweep.py` sent 32 more requests to `lfm2.5-thinking:1.2b` (four prompts, with
and without a system message, four seeds). 19 gave a chunk with two calls. The
other 13 gave no tool call. The fixture request is the shortest case. Its size
was 26452 bytes for each of the four seeds.

## Probes on Ollama directly

`ollama_direct.py` sent two prompts to each of three models.

| Model | Result |
| --- | --- |
| `lfm2.5-thinking:1.2b` | Both prompts: two calls in one chunk |
| `llama3.2:1b` | Both prompts: one call per chunk |
| `functiongemma:270m` | One prompt: one call per chunk. The other prompt: no call |
