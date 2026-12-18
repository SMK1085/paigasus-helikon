#!/usr/bin/env bash
# SMA-958 capture probes. Run from the probe folder: bash capture.sh
# Loads the repo .env in this process only. Prints no key. Saves bodies only
# (no response headers), so no account data lands in the output.
set -u
REPO=$(git rev-parse --show-toplevel)
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$HERE/out
mkdir -p "$OUT"
set -a; . "$REPO/.env"; set +a
for v in ANTHROPIC_API_KEY OPENAI_API_KEY GEMINI_API_KEY; do
  if [ -z "${!v:-}" ]; then echo "MISSING $v"; fi
done

# capture <name> <url> <auth-header-name> <auth-value> <request-file>
capture() {
  local name=$1 url=$2 hname=$3 hval=$4 req=$5
  cp "$req" "$OUT/$name.request.json"
  local when; when=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  local code
  local rc
  code=$(curl -sS -N --max-time 120 -o "$OUT/$name.raw" -w '%{http_code}' \
    -H "content-type: application/json" -H "$hname: $hval" \
    ${EXTRA_HEADER:+-H "$EXTRA_HEADER"} \
    --data-binary @"$req" "$url")
  rc=$?
  local bytes sha
  bytes=$(wc -c < "$OUT/$name.raw" | tr -d ' ')
  sha=$(shasum -a 256 "$OUT/$name.raw" | cut -d' ' -f1)
  printf 'name=%s\nurl=%s\nutc=%s\nhttp=%s\ncurl_exit=%s\nbytes=%s\nsha256=%s\n' \
    "$name" "$url" "$when" "$code" "$rc" "$bytes" "$sha" > "$OUT/$name.meta"
  echo "$name: http=$code bytes=$bytes curl_exit=$rc"
  if [ "$rc" -ne 0 ]; then
    echo "WARNING: probe $name: curl exit status $rc" >&2
    return 1
  fi
}

# ---- anthropic: the structured-output path (synthesized forced tool) ----
EXTRA_HEADER="anthropic-version: 2023-06-01"
for r in anthropic_structured_zero_props anthropic_structured_json_object; do
  capture "$r" https://api.anthropic.com/v1/messages x-api-key "$ANTHROPIC_API_KEY" "$HERE/requests/$r.json" || exit 1
done
unset EXTRA_HEADER

# ---- openai/chat: probes for any batch shape ----
for r in openai_chat_parallel_two_tools openai_chat_parallel_two_zero_arg openai_chat_zero_arg_auto openai_chat_41mini_parallel_two_zero_arg; do
  capture "$r" https://api.openai.com/v1/chat/completions authorization "Bearer $OPENAI_API_KEY" "$HERE/requests/$r.json" || exit 1
done

# ---- litellm: proxy with a Gemini backend ----
IMG='ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305'
cid=$(docker run -d --rm -p 127.0.0.1:4000:4000 -e GEMINI_API_KEY \
  -v "$HERE/litellm_config.yaml:/app/config.yaml:ro" "$IMG" --config /app/config.yaml --port 4000)
if [ $? -ne 0 ] || [ -z "$cid" ]; then
  echo "docker run failed: the LiteLLM proxy did not start" >&2
  exit 1
fi
echo "litellm container started"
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
cp "$HERE/litellm_config.yaml" "$OUT/litellm_gemini.litellm_config.yaml"
for r in litellm_gemini_parallel_two_zero_arg litellm_gemini_parallel_two_tools litellm_gemini_zero_arg_forced; do
  capture "$r" http://localhost:4000/v1/chat/completions authorization "Bearer sk-1234" "$HERE/requests/$r.json" || { docker stop "$cid" >/dev/null 2>&1; exit 1; }
done
docker logs "$cid" 2>&1 | grep -iE "LiteLLM: Proxy|version" | head -3 > "$OUT/litellm_version.txt"
docker stop "$cid" >/dev/null
echo "done. outputs in $OUT"
