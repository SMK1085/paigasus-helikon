#!/usr/bin/env python3
"""SMA-898 live probe: is the Gemini chunk with `finishReason` always the last chunk?

Run:   GEMINI_API_KEY=... python3 -I <this file> <out-dir>
Check: python3 -I <this file> --scan <file.raw> [...]    (no network, no key)

Each case streams one turn from `streamGenerateContent?alt=sse` (Developer API).
The body goes byte for byte to `<out-dir>/<model>.<case>.<n>.raw`. One summary
line for each turn goes to stdout and to `<out-dir>/summary.jsonl`.
The key is read from the environment only. It is never printed or written.
"""

import json
import os
import re
import sys
import time
import urllib.error
import urllib.request

BASE = "https://generativelanguage.googleapis.com/v1beta/models"
RUNS = 3
WEATHER = {
    "name": "get_weather",
    "description": "Get the weather of a city.",
    "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]},
}


def body(text, config=None, tools=None):
    out = {"contents": [{"role": "user", "parts": [{"text": text}]}]}
    if config:
        out["generationConfig"] = config
    if tools:
        out["tools"] = tools
    return out


CASES = {
    "text_short": body("Say hello in one short sentence."),
    "text_long": body("Write about 1200 words on the history of double-entry bookkeeping."),
    "max_tokens": body("Write about 1200 words on index funds.", {"maxOutputTokens": 300}),
    "thoughts": body(
        "A loan of 10000 EUR has 5% yearly interest and 24 equal monthly payments. What is one payment?",
        {"thinkingConfig": {"includeThoughts": True}},
    ),
    "json_schema": body(
        "Give three sample bank transactions.",
        {
            "responseMimeType": "application/json",
            "responseSchema": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {"kind": {"type": "string"}, "amount": {"type": "number"}},
                    "required": ["kind", "amount"],
                },
            },
        },
    ),
    "google_search": body("What is the current ECB deposit rate? Search the web.", tools=[{"googleSearch": {}}]),
    "code_execution": body(
        "Use code to compute the sum of the first 50 prime numbers.", tools=[{"codeExecution": {}}]
    ),
    "tool_call": body("What is the weather in Berlin?", tools=[{"functionDeclarations": [WEATHER]}]),
    "text_and_tools": body(
        "First write two sentences about your plan. Then get the weather in Berlin, Paris and Rome.",
        tools=[{"functionDeclarations": [WEATHER]}],
    ),
}


def scan(raw):
    """Describe what comes after the first chunk that has a populated `finishReason`."""
    chunks, other = [], []
    for block in re.split(r"\r?\n\r?\n", raw.decode("utf-8", "replace")):
        data = "\n".join(l[5:].lstrip(" ") for l in block.splitlines() if l.startswith("data:"))
        if not data:
            continue
        try:
            chunks.append(json.loads(data))
        except ValueError:
            other.append(data[:80])
    finish_at, reasons, after, usage_at = None, [], [], []
    for i, c in enumerate(chunks):
        cand = (c.get("candidates") or [{}])[0]
        if c.get("usageMetadata"):
            usage_at.append(i)
        if finish_at is not None:
            parts = (cand.get("content") or {}).get("parts") or []
            after.append({"at": i, "keys": sorted(c), "candidate_keys": sorted(cand),
                          "part_keys": [sorted(p) for p in parts],
                          "text_chars": sum(len(p.get("text", "")) for p in parts)})
        if cand.get("finishReason"):
            reasons.append(cand["finishReason"])
            finish_at = i if finish_at is None else finish_at
    last = (chunks[finish_at].get("candidates") or [{}])[0] if finish_at is not None else {}
    return {
        "chunks": len(chunks),
        "finish_at": finish_at,
        "finish_is_last": finish_at is not None and finish_at == len(chunks) - 1 and not other,
        "reasons": reasons,
        "usage_on_finish_chunk": finish_at in usage_at,
        "finish_candidate_keys": sorted(last),
        "after_finish": after,
        "not_json": other,
    }


def request(url, key, payload=None):
    data = json.dumps(payload).encode() if payload is not None else None
    headers = {"x-goog-api-key": key, "content-type": "application/json"}
    return urllib.request.urlopen(urllib.request.Request(url, data=data, headers=headers), timeout=300)


def models(key):
    """The two flash models that the crate tests, and the newest `pro` model."""
    with request(BASE + "?pageSize=1000", key) as r:
        names = [m["name"].split("/", 1)[1] for m in json.load(r).get("models", [])
                 if "generateContent" in m.get("supportedGenerationMethods", [])]
    pros = [(tuple(int(x) for x in m.group(1).split(".")), m.group(2) is None, n)
            for n in names if (m := re.fullmatch(r"gemini-(\d+(?:\.\d+)?)-pro(-preview)?", n))]
    picked = [n for n in ("gemini-3.8-flash", "gemini-3.6-flash") if n in names]
    return picked + ([max(pros)[2]] if pros else [])


def turn(key, model, payload):
    """Return (status, raw body, seconds from the last `finishReason` read to the end of the body)."""
    try:
        with request(f"{BASE}/{model}:streamGenerateContent?alt=sse", key, payload) as r:
            raw, seen = b"", None
            while part := r.read1(65536):
                raw += part
                if seen is None and re.search(rb'"finishReason"\s*:\s*"', raw):
                    seen = time.monotonic()
            gap = round(time.monotonic() - seen, 4) if seen else None
            return r.status, raw, gap
    except urllib.error.HTTPError as e:
        return e.code, e.read(), None


def main():
    if sys.argv[1:2] == ["--scan"]:
        for path in sys.argv[2:]:
            with open(path, "rb") as f:
                print(path, json.dumps(scan(f.read())))
        return
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    key = os.environ.get("GEMINI_API_KEY") or os.environ.get("GOOGLE_API_KEY")
    if not key:
        sys.exit("GEMINI_API_KEY is not set")
    out = sys.argv[1]
    os.makedirs(out, exist_ok=True)
    total = last = 0
    with open(os.path.join(out, "summary.jsonl"), "a", encoding="utf-8") as log:
        for model in models(key):
            for case, payload in CASES.items():
                for n in range(1, RUNS + 1):
                    row = {"model": model, "case": case, "n": n}
                    try:
                        status, raw, gap = turn(key, model, payload)
                        with open(os.path.join(out, f"{model}.{case}.{n}.raw"), "wb") as f:
                            f.write(raw)
                        row.update(status=status, seconds_finish_to_end=gap)
                        if status == 200:
                            row.update(scan(raw))
                            total += 1
                            last += row["finish_is_last"]
                    except Exception as e:  # one failed turn must not stop the probe
                        row["error"] = type(e).__name__
                    print(json.dumps(row), flush=True)
                    log.write(json.dumps(row) + "\n")
    print(f"DONE: finishReason was on the last chunk in {last} of {total} turns with HTTP 200")


if __name__ == "__main__":
    main()
