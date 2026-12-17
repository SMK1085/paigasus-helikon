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
