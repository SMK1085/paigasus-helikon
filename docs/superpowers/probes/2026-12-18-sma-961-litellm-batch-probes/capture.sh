#!/usr/bin/env bash
# SMA-961: make the fixture capture again. Run from this folder: bash capture.sh
# It needs Docker and no API key. It writes to out/, which is not committed.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(git -C "$HERE" rev-parse --show-toplevel)
FIX=$REPO/tests/provider-stream-conformance/fixtures/litellm/reasoning_parallel_tools
OLLAMA='ollama/ollama@sha256:f9a92abdf334d4b28a0f4549ba42b155382ed8cfb154e9a88411daa61fad8c60'
LITELLM='ghcr.io/berriai/litellm@sha256:3a1980074ff2ac13883e0ffee1bebec345d8addd004be251079cee173b0e8305'
OUT=$HERE/out
mkdir -p "$OUT"
cleanup() {
  docker rm -f sma961-litellm sma961-ollama >/dev/null 2>&1 || true
  docker network rm sma961 >/dev/null 2>&1 || true
}
# The network name is the lock. A second run fails here, before the trap, so it
# does not remove the containers of the first run.
docker network create sma961 >/dev/null
trap cleanup EXIT
docker run -d --name sma961-ollama --network sma961 "$OLLAMA" >/dev/null
ready=0
for _ in $(seq 1 60); do
  if docker exec sma961-ollama ollama list >/dev/null 2>&1; then ready=1; break; fi
  sleep 1
done
[ "$ready" -eq 1 ] || { docker logs sma961-ollama >&2; echo "Ollama did not become ready" >&2; exit 1; }
docker exec sma961-ollama ollama pull lfm2.5-thinking:1.2b
# The tag can move. The fixture came from the model id below.
docker exec sma961-ollama ollama list
docker exec sma961-ollama ollama list | grep 95bd9d45385f >/dev/null \
  || echo "WARNING: the model id is not 95bd9d45385f, the id of the fixture" >&2
docker run -d --name sma961-litellm --network sma961 -p 127.0.0.1:4961:4000 \
  -v "$FIX.litellm_config.yaml:/app/config.yaml:ro" "$LITELLM" \
  --config /app/config.yaml --port 4000 >/dev/null
ready=0
for _ in $(seq 1 90); do
  if curl -sf http://localhost:4961/health/liveliness >/dev/null 2>&1; then ready=1; break; fi
  sleep 2
done
[ "$ready" -eq 1 ] || { echo "the LiteLLM proxy did not become ready" >&2; exit 1; }
date -u +%Y-%m-%dT%H:%M:%SZ
curl -sS -N --fail -o "$OUT/reasoning_parallel_tools.raw" \
  -H 'content-type: application/json' -H 'authorization: Bearer sk-1234' \
  --data-binary @"$FIX.request.json" http://localhost:4961/v1/chat/completions
wc -c "$OUT/reasoning_parallel_tools.raw"
shasum -a 256 "$OUT/reasoning_parallel_tools.raw"
(cd "$HERE" && python3 scan.py)
