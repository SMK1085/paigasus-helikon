#!/usr/bin/env bash
set -u
REPO=/Users/smaschek/dev/paigasus/paigasus-helikon
HERE=/private/tmp/claude-501/s/304554438821/scratchpad/sma958
OUT=$HERE/out; mkdir -p "$OUT"
set -a; . "$REPO/.env"; set +a
. "$HERE/lib.sh"
# Model IDs only (no other account data).
curl -sS -H "authorization: Bearer $OPENAI_API_KEY" https://api.openai.com/v1/models \
  | python3 -I -c "import json,sys; print('\n'.join(sorted(m['id'] for m in json.load(sys.stdin)['data'] if m['id'].startswith(('gpt','o')))))" > "$OUT/openai_model_ids.txt"
echo "openai model ids: $(wc -l < "$OUT/openai_model_ids.txt")"
for r in r2_openai_gpt5_parallel_two_zero_arg r2_openai_gpt5_text_then_tool r2_openai_4omini_parallel_two_tools; do
  capture "$r" https://api.openai.com/v1/chat/completions authorization "Bearer $OPENAI_API_KEY" "$HERE/req/$r.json"
done
IMG='ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305'
cid=$(docker run -d --rm -p 4000:4000 -e GEMINI_API_KEY \
  -v "$HERE/litellm_config.yaml:/app/config.yaml:ro" "$IMG" --config /app/config.yaml --port 4000)
for i in $(seq 1 90); do curl -sf http://localhost:4000/health/liveliness >/dev/null 2>&1 && break; sleep 2; done
for r in r2_litellm_gemini_text_then_tool r2_litellm_gemini_reasoning_text r2_litellm_gemini_reasoning_tool; do
  capture "$r" http://localhost:4000/v1/chat/completions authorization "Bearer sk-1234" "$HERE/req/$r.json"
done
docker stop "$cid" >/dev/null
echo "done"
