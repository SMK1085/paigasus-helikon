#!/usr/bin/env bash
# SMA-859 probes: 14 requests. Needs OPENAI_API_KEY and ANTHROPIC_API_KEY in the
# .env file of the main checkout, and the AWS profile below.
# The script prints no key. It passes the keys to curl on a file descriptor, so
# they are not in the process list.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
MAIN=$(cd "$(git -C "$HERE" rev-parse --path-format=absolute --git-common-dir)/.." && pwd)
OUT=$HERE/out
PROFILE=${AWS_PROFILE:-maip-dev-admin}
REGION=eu-central-1
BEDROCK_MODEL=eu.anthropic.claude-haiku-5-5
mkdir -p "$OUT"
# shellcheck disable=SC1091
[ -f "$MAIN/.env" ] && . "$MAIN/.env"
failed=0

# capture <name> <url> <curl config text with the credentials> [curl args...]
capture() {
  local name=$1 url=$2 auth=$3; shift 3
  local when code rc
  when=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  code=$(curl -sS -N --max-time 120 -o "$OUT/$name.raw" -w '%{http_code}' \
    -K <(printf '%s\n' "$auth") -H 'content-type: application/json' "$@" \
    --data-binary @"$HERE/requests/$name.json" "$url")
  rc=$?
  printf 'name=%s\nurl=%s\nutc=%s\nhttp=%s\ncurl_exit=%s\nbytes=%s\nsha256=%s\n' \
    "$name" "$url" "$when" "$code" "$rc" \
    "$(wc -c < "$OUT/$name.raw" | tr -d ' ')" \
    "$(shasum -a 256 "$OUT/$name.raw" | cut -d' ' -f1)" > "$OUT/$name.meta"
  echo "$name: http=$code curl_exit=$rc"
  if [ "$rc" -ne 0 ] || [ "$code" != 200 ]; then failed=1; fi
}

if [ -n "${ANTHROPIC_API_KEY:-}" ]; then
  auth="header = \"x-api-key: $ANTHROPIC_API_KEY\""
  for n in anthropic_single anthropic_parallel_{1,2,3}; do
    capture "$n" https://api.anthropic.com/v1/messages "$auth" -H 'anthropic-version: 2023-06-01'
  done
else
  echo "SKIPPED anthropic: ANTHROPIC_API_KEY is not set"; failed=1
fi

if [ -n "${OPENAI_API_KEY:-}" ]; then
  auth="header = \"authorization: Bearer $OPENAI_API_KEY\""
  for n in openai_chat_single openai_chat_parallel_{1,2,3}; do
    capture "$n" https://api.openai.com/v1/chat/completions "$auth"
  done
  for n in openai_responses_parallel_{1,2,3}; do
    capture "$n" https://api.openai.com/v1/responses "$auth"
  done
else
  echo "SKIPPED openai: OPENAI_API_KEY is not set"; failed=1
fi

if creds=$(aws configure export-credentials --profile "$PROFILE" --format env-no-export); then
  field() { printf '%s\n' "$creds" | sed -n "s/^$1=//p"; }
  auth="user = \"$(field AWS_ACCESS_KEY_ID):$(field AWS_SECRET_ACCESS_KEY)\""
  token=$(field AWS_SESSION_TOKEN)
  [ -n "$token" ] && auth="$auth
header = \"x-amz-security-token: $token\""
  for n in bedrock_parallel_{1,2,3}; do
    capture "$n" "https://bedrock-runtime.$REGION.amazonaws.com/model/$BEDROCK_MODEL/converse-stream" \
      "$auth" --aws-sigv4 "aws:amz:$REGION:bedrock"
  done
else
  echo "SKIPPED bedrock: no credentials for the profile $PROFILE (run: aws sso login --profile $PROFILE)"; failed=1
fi

[ "$failed" -eq 0 ] && echo "ALL 14 CAPTURES OK" || echo "SOME CAPTURES FAILED OR WERE SKIPPED"
exit "$failed"
