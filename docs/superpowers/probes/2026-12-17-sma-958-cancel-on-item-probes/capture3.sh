#!/usr/bin/env bash
set -u
REPO=$(git rev-parse --show-toplevel)
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$HERE/out; mkdir -p "$OUT"
set -a; . "$REPO/.env"; set +a
. "$HERE/lib.sh"
for r in r3_openai_gpt_54_mini_parallel_two_zero_arg r3_openai_gpt_54_mini_zero_arg_forced r3_openai_gpt_55_parallel_two_zero_arg r3_openai_gpt_55_zero_arg_forced; do
  capture "$r" https://api.openai.com/v1/chat/completions authorization "Bearer $OPENAI_API_KEY" "$HERE/requests/$r.json" || exit 1
done
IMG='ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305'
cp "$HERE/litellm_config_r3.yaml" "$OUT/litellm_anthropic.litellm_config.yaml"
cid=$(docker run -d --rm -p 127.0.0.1:4000:4000 -e ANTHROPIC_API_KEY \
  -v "$HERE/litellm_config_r3.yaml:/app/config.yaml:ro" "$IMG" --config /app/config.yaml --port 4000)
if [ $? -ne 0 ] || [ -z "$cid" ]; then
  echo "docker run failed: the LiteLLM proxy did not start" >&2
  exit 1
fi
ready=0
for i in $(seq 1 90); do
  if curl -sf http://localhost:4000/health/liveliness >/dev/null 2>&1; then ready=1; break; fi
  sleep 2
done
if [ "$ready" -ne 1 ]; then
  echo "the LiteLLM proxy did not become ready" >&2
  docker stop "$cid" >/dev/null 2>&1
  exit 1
fi
for r in r3_litellm_anthropic_thinking_text r3_litellm_anthropic_structured_zero_props; do
  capture "$r" http://localhost:4000/v1/chat/completions authorization "Bearer sk-1234" "$HERE/requests/$r.json" || { docker stop "$cid" >/dev/null 2>&1; exit 1; }
done
docker stop "$cid" >/dev/null
echo "done"
