#!/usr/bin/env bash
set -u
REPO=/Users/smaschek/dev/paigasus/paigasus-helikon
HERE=/private/tmp/claude-501/s/304554438821/scratchpad/sma958
OUT=$HERE/out; mkdir -p "$OUT"
set -a; . "$REPO/.env"; set +a
. "$HERE/lib.sh"
for r in r3_openai_gpt_54_mini_parallel_two_zero_arg r3_openai_gpt_54_mini_zero_arg_forced r3_openai_gpt_55_parallel_two_zero_arg r3_openai_gpt_55_zero_arg_forced; do
  capture "$r" https://api.openai.com/v1/chat/completions authorization "Bearer $OPENAI_API_KEY" "$HERE/req/$r.json"
done
IMG='ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305'
cp "$HERE/litellm_config_r3.yaml" "$OUT/litellm_anthropic.litellm_config.yaml"
cid=$(docker run -d --rm -p 4000:4000 -e ANTHROPIC_API_KEY \
  -v "$HERE/litellm_config_r3.yaml:/app/config.yaml:ro" "$IMG" --config /app/config.yaml --port 4000)
for i in $(seq 1 90); do curl -sf http://localhost:4000/health/liveliness >/dev/null 2>&1 && break; sleep 2; done
for r in r3_litellm_anthropic_thinking_text r3_litellm_anthropic_structured_zero_props; do
  capture "$r" http://localhost:4000/v1/chat/completions authorization "Bearer sk-1234" "$HERE/req/$r.json"
done
docker stop "$cid" >/dev/null
echo "done"
