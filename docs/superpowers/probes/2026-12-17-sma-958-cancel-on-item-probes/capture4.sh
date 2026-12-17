#!/usr/bin/env bash
set -u
REPO=$(git rev-parse --show-toplevel)
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=$HERE/out; mkdir -p "$OUT"
set -a; . "$REPO/.env"; set +a
. "$HERE/lib.sh"
for r in r4_openai_gpt_54_mini_text_then_tool r4_openai_gpt_54_mini_text_only r4_openai_gpt_55_text_then_tool r4_openai_gpt_55_text_only; do
  capture "$r" https://api.openai.com/v1/chat/completions authorization "Bearer $OPENAI_API_KEY" "$HERE/requests/$r.json" || exit 1
done
echo done
