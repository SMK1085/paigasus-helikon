#!/usr/bin/env bash
# SMA-879 probe: does the Anthropic Messages API send `end_turn` after a
# tool_use block? Streaming, one tool per request, tool_choice tool/any/auto.
# Reads ANTHROPIC_API_KEY from the environment. Never prints it.
set -u
: "${ANTHROPIC_API_KEY:?set ANTHROPIC_API_KEY first}"

OUT="${OUT:-$(mktemp -d)}"
mkdir -p "$OUT"
MODELS=(claude-haiku-5-5 claude-sonnet-5-5 claude-opus-5-5 claude-sonnet-4-6 claude-haiku-4-5)
REPEATS=3

WEATHER_TOOL='{"name":"get_weather","description":"Get the current weather for a city.","input_schema":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}'
# Same name and shape as the SDK synthesized structured-output tool is not
# needed for the stop value; a plain object schema stands in for it.
OUTPUT_TOOL='{"name":"final_answer","description":"Return the final answer as structured data.","input_schema":{"type":"object","properties":{"city":{"type":"string"},"summary":{"type":"string"}},"required":["city","summary"]}}'

probe() { # model choice tool_json tool_name n
  local model=$1 choice=$2 tool=$3 name=$4 n=$5 tc body file
  case $choice in
    tool) tc="{\"type\":\"tool\",\"name\":\"$name\"}" ;;
    any)  tc='{"type":"any"}' ;;
    auto) tc='{"type":"auto"}' ;;
  esac
  body=$(jq -n --arg m "$model" --argjson t "$tool" --argjson tc "$tc" '{
    model:$m, max_tokens:512, stream:true, tools:[$t], tool_choice:$tc,
    messages:[{role:"user",content:"What is the weather in Berlin right now? Use the tool."}]}')
  file="$OUT/${model}_${choice}_${name}_${n}.sse"
  curl -sS --no-buffer https://api.anthropic.com/v1/messages \
    -H "x-api-key: $ANTHROPIC_API_KEY" -H 'anthropic-version: 2023-06-01' \
    -H 'content-type: application/json' -d "$body" > "$file"
  local stop blocks
  stop=$(grep '^data:' "$file" | sed 's/^data: //' | jq -r 'select(.type=="message_delta") | .delta.stop_reason' 2>/dev/null | paste -sd, -)
  blocks=$(grep '^data:' "$file" | sed 's/^data: //' | jq -r 'select(.type=="content_block_start") | .content_block.type' 2>/dev/null | paste -sd+ -)
  [ -z "$stop" ] && stop="ERROR:$(grep -o '"message":"[^"]*"' "$file" | head -1)"
  printf '%-18s %-5s %-13s #%s  blocks=%-22s stop_reason=%s\n' "$model" "$choice" "$name" "$n" "$blocks" "$stop"
}

for m in "${MODELS[@]}"; do
  for i in $(seq 1 $REPEATS); do
    probe "$m" tool "$WEATHER_TOOL" get_weather "$i"
    probe "$m" tool "$OUTPUT_TOOL"  final_answer "$i"
    probe "$m" any  "$WEATHER_TOOL" get_weather "$i"
    probe "$m" auto "$WEATHER_TOOL" get_weather "$i"
  done
done
echo "captures: $OUT"
