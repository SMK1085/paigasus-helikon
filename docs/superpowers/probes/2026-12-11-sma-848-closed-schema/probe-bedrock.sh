#!/bin/bash
# Usage: CASES=<cases file> OUT=<output folder> bash probe-bedrock.sh
# Export the AWS credentials first. CASES and OUT have no default. Optional: BEDROCK_MODEL_ID,
# AWS_DEFAULT_REGION. OUT gets one result per case (NNN.json or NNN.err), numbered from 001.
# The script refuses a non-empty OUT unless OVERWRITE=1. The committed folder out-bedrock holds
# evidence. Use a new folder for a new run.
# Sends one Converse request per schema in CASES. Prints OK or ERROR, the stopReason, the
# text or the API error. It does not use --debug, so no signed header or token touches the disk.
# The RequestId is not recorded.
cd "$(dirname "$0")" || exit 1
MODEL="${BEDROCK_MODEL_ID:-global.anthropic.claude-sonnet-5-5}"
export AWS_DEFAULT_REGION="${AWS_DEFAULT_REGION:-us-east-1}"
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
n=0
while IFS= read -r line || [ -n "$line" ]; do
  n=$((n + 1))
  name=$(jq -r .name <<<"$line")
  jq -c --arg m "$MODEL" '{modelId:$m,messages:[{role:"user",content:[{text:"Return any valid value for the schema."}]}],inferenceConfig:{maxTokens:2000},outputConfig:{textFormat:{type:"json_schema",structure:{jsonSchema:{schema:(.schema|tojson),name:"probe"}}}}}' <<<"$line" > "$tmp/req.json"
  if aws bedrock-runtime converse --cli-input-json "file://$tmp/req.json" --output json >"$tmp/out.json" 2>"$tmp/err.log"; then
    ok=1
  else
    ok=0
  fi
  rid=""
  err=$(tr '\n' ' ' <"$tmp/err.log" | head -c 600)
  rm -f "$tmp/err.log"
  label=$(printf '%03d' "$n")
  rm -f "$OUT/$label.json" "$OUT/$label.err"
  if [ "$ok" = 1 ]; then
    cp "$tmp/out.json" "$OUT/$label.json"
    stop=$(jq -r '.stopReason // "-"' "$tmp/out.json")
    echo "$name => OK stopReason=$stop request_id=${rid:--}: $(jq -r '[.output.message.content[]|.text // empty]|join("")' "$tmp/out.json" | head -c 200)"
  else
    echo "$err" > "$OUT/$label.err"
    echo "$name => ERROR stopReason=- request_id=${rid:--}: $(head -c 300 <<<"$err")"
  fi
  rm -f "$tmp/out.json"
done < "$CASES"
