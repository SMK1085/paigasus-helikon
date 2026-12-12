#!/bin/bash
# Usage: ANTHROPIC_API_KEY must be set. Optional: MODEL (default claude-sonnet-5-5),
# CASES (default cases.jsonl), OUT (default out-anthropic; one response body per case).
# Sends one request per schema in CASES. Prints the HTTP status, the stop_reason, the
# request id and the text or the API error message. It never prints the key.
cd "$(dirname "$0")" || exit 1
: "${ANTHROPIC_API_KEY:?set ANTHROPIC_API_KEY}"
MODEL="${MODEL:-claude-sonnet-5-5}"
OUT="${OUT:-out-anthropic}"
mkdir -p "$OUT" || exit 1
tmp=$(mktemp -d) || exit 1
trap 'rm -rf "$tmp"' EXIT
n=0
while IFS= read -r line; do
  n=$((n + 1))
  name=$(jq -r .name <<<"$line")
  jq -c --arg m "$MODEL" '{model:$m,max_tokens:2000,messages:[{role:"user",content:"Return any valid value for the schema."}],output_config:{format:{type:"json_schema",schema:.schema}}}' <<<"$line" > "$tmp/req.json"
  code=$(curl -s -o "$tmp/body" -D "$tmp/headers" -w '%{http_code}' https://api.anthropic.com/v1/messages \
    -H "x-api-key: $ANTHROPIC_API_KEY" -H "anthropic-version: 2023-06-01" -H "content-type: application/json" --data-binary "@$tmp/req.json")
  rid=$(grep -i '^request-id:' "$tmp/headers" | tr -d '\r' | awk '{print $2}')
  cp "$tmp/body" "$OUT/$(printf '%03d' "$n").json"
  if [ "$code" = "200" ]; then
    stop=$(jq -r '.stop_reason // "-"' "$tmp/body")
    out=$(jq -r '[.content[]|select(.type=="text")|.text]|join("")' "$tmp/body" | head -c 200)
    echo "$name => 200 stop_reason=$stop request_id=${rid:--}: $out"
  else
    echo "$name => $code stop_reason=- request_id=${rid:--}: $(jq -r '.error.message // .' "$tmp/body" | head -c 300)"
  fi
done < "${CASES:-cases.jsonl}"
