#!/usr/bin/env bash
set -u
REPO=/Users/smaschek/dev/paigasus/paigasus-helikon
HERE=/private/tmp/claude-501/s/304554438821/scratchpad/sma958
OUT=$HERE/out; mkdir -p "$OUT"
set -a; . "$REPO/.env"; set +a
. "$HERE/lib.sh"
for r in r4_openai_gpt_54_mini_text_then_tool r4_openai_gpt_54_mini_text_only r4_openai_gpt_55_text_then_tool r4_openai_gpt_55_text_only; do
  capture "$r" https://api.openai.com/v1/chat/completions authorization "Bearer $OPENAI_API_KEY" "$HERE/req/$r.json"
done
echo done
