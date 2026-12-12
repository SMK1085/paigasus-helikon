#!/bin/bash
# Usage: CASES=<cases file> OUT=<output folder> bash probe.sh
# ANTHROPIC_API_KEY must be set. CASES and OUT have no default. Optional: MODEL (default
# claude-sonnet-5-5). OUT gets one response body per case, numbered from 001.
# The script refuses a non-empty OUT unless OVERWRITE=1. The committed folders out-anthropic and
# out-anthropic-cases4 hold evidence. Use a new folder for a new run.
# Sends one request per schema in CASES. Prints the HTTP status, the stop_reason, the
# request id and the text or the API error message. It never prints the key, and the key is not
# a curl argument.
cd "$(dirname "$0")" || exit 1
: "${ANTHROPIC_API_KEY:?set ANTHROPIC_API_KEY}"
MODEL="${MODEL:-claude-sonnet-5-5}"
: "${CASES:?set CASES to a cases file, for example CASES=cases4.jsonl}"
: "${OUT:?set OUT to a new output folder. The folders out-anthropic, out-anthropic-cases4 and out-bedrock hold committed evidence}"
if [ -d "$OUT" ] && [ -n "$(ls -A "$OUT")" ] && [ "${OVERWRITE:-}" != 1 ]; then
  echo "Refusing to run: $OUT exists and is not empty. It can hold committed evidence. Set OVERWRITE=1 to write into it." >&2
  exit 1
fi
mkdir -p "$OUT" || exit 1
tmp=$(mktemp -d) || exit 1
chmod 700 "$tmp"
trap 'rm -rf "$tmp"' EXIT
# The key goes to curl in a mode-600 header file, so it is not in the process list. printf is a
# shell builtin, so it starts no process that shows the key.
(umask 077 && printf 'x-api-key: %s\n' "$ANTHROPIC_API_KEY" > "$tmp/auth") || exit 1
n=0
while IFS= read -r line || [ -n "$line" ]; do
  n=$((n + 1))
  name=$(jq -r .name <<<"$line")
  jq -c --arg m "$MODEL" '{model:$m,max_tokens:2000,messages:[{role:"user",content:"Return any valid value for the schema."}],output_config:{format:{type:"json_schema",schema:.schema}}}' <<<"$line" > "$tmp/req.json"
  label=$(printf '%03d' "$n")
  rm -f "$tmp/body" "$tmp/headers" "$OUT/$label.json"
  code=$(curl -s -o "$tmp/body" -D "$tmp/headers" -w '%{http_code}' https://api.anthropic.com/v1/messages \
    -H "@$tmp/auth" -H "anthropic-version: 2023-06-01" -H "content-type: application/json" --data-binary "@$tmp/req.json")
  rc=$?
  rid=$(grep -i '^request-id:' "$tmp/headers" 2>/dev/null | tr -d '\r' | awk '{print $2}')
  if [ "$rc" != 0 ] || [ ! -s "$tmp/body" ]; then
    rm -f "$tmp/body"
    echo "$name => $code stop_reason=- request_id=${rid:--}: no complete response (curl exit $rc), nothing written for $label"
    continue
  fi
  cp "$tmp/body" "$OUT/$label.json"
  if [ "$code" = "200" ]; then
    stop=$(jq -r '.stop_reason // "-"' "$tmp/body")
    out=$(jq -r '[.content[]|select(.type=="text")|.text]|join("")' "$tmp/body" | head -c 200)
    echo "$name => 200 stop_reason=$stop request_id=${rid:--}: $out"
  else
    echo "$name => $code stop_reason=- request_id=${rid:--}: $(jq -r '.error.message // .' "$tmp/body" | head -c 300)"
  fi
done < "$CASES"
