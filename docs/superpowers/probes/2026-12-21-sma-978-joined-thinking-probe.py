#!/usr/bin/env python3
"""SMA-978 probe: does a thinking block that joins an open tool round survive
the prefix check under `drop_block`?

Run:  ANTHROPIC_API_KEY=... python3 -I <this file>
Optional: PROBE_MODEL (default claude-sonnet-5-5), PROBE_RUNS (default 1),
PROBE_OUT (a directory; default a new private temp directory).

The script sends the body that the crate sends for `ExtendedThinking::Adaptive`
(`thinking.block_binding.prefix_mismatch_behavior = "drop_block"`, the beta
header `thinking-binding-controls-2026-08-01`, effort `max`). It counts the
`thinking_dropped` entries in `input_transformations` of each response.

Shapes (after `user q`; `T0` is the thinking of the first response `R1`,
`T` is the thinking of a later response `R2` with call `t3`):

- `natural`        asst[T0, t1, t2], user[r1, r2, text], asst[T, b, t3], user[r3]
                   (control: each block at its own position, expect 0 drops)
- `joined_keep`    asst[T0, t1, t2, T, b, t3], user[r1, r2, r3, text]
                   (the translator output today)
- `joined_drop`    asst[T0, t1, t2, b, t3], user[r1, r2, r3, text]
                   (option 2: the joined item loses its thinking)
- `*_next`         the shape above, then the model's answer `R3` (with its
                   thinking `T3`), then one more user text. This shows if a
                   drop at the join point also costs the thinking of a later
                   response.

`R2` comes from two sources:

- `after_result`: the natural second turn, after the results of `R1`. This is
  the SMA-834 / SMA-836 assumption (same conversation, later response).
- `foreign`: a first turn of a different conversation. This is the
  ParallelAgent path (a different branch made the joined message).

The key is read from the environment only. The script prints and writes no
key, no signature, no redacted data and no thinking text.
"""

import json
import os
import sys
import tempfile
import urllib.error
import urllib.request

KEY = os.environ.get("ANTHROPIC_API_KEY")
if not KEY:
    sys.exit("ANTHROPIC_API_KEY is not set")

URL = "https://api.anthropic.com/v1/messages"
MODEL = os.environ.get("PROBE_MODEL", "claude-sonnet-5-5")
RUNS = int(os.environ.get("PROBE_RUNS", "1"))
OUT = os.path.join(os.environ.get("PROBE_OUT") or tempfile.mkdtemp(prefix="sma978-"), "results.jsonl")
BETA = "thinking-binding-controls-2026-08-01"
# The thinking body that the crate sends for ExtendedThinking::Adaptive (src/translate/mod.rs).
ADAPTIVE = {"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}
TOOLS = [{
    "name": "ping",
    "description": "Ping one host and return its latency.",
    "input_schema": {"type": "object", "properties": {"host": {"type": "string"}}, "required": ["host"]},
}]
Q = ("Ping the hosts alpha and beta. Call the ping tool for both hosts in one response, "
     "in parallel. Think briefly before you call the tools.")
NEXT_CALL = "Now ping the host gamma. Think briefly first, then write one short sentence, then call the tool."
FOREIGN_Q = "Ping the host gamma. Think briefly first, then write one short sentence, then call the tool."
SUMMARY = "Summarise the results in one sentence. Think briefly first."
MORE = "Thanks. Add one more sentence about the slowest host. Think briefly first."
TRIES = 3
SECRET_KEYS = {"signature", "data", "thinking", "text"}


def post(messages):
    body = {"model": MODEL, "max_tokens": 8000, "thinking": ADAPTIVE,
            "output_config": {"effort": "max"}, "tools": TOOLS, "messages": messages}
    headers = {"x-api-key": KEY, "anthropic-version": "2023-06-01",
               "content-type": "application/json", "anthropic-beta": BETA}
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=600) as r:
            return r.status, json.loads(r.read().decode())
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        try:
            return e.code, json.loads(raw)
        except ValueError:
            return e.code, {"raw": raw[:500]}
    except urllib.error.URLError as e:  # no HTTP response at all
        return 0, {"transport_error": str(e.reason)}


def clean(block):
    """The block as an input block. Unknown fields go away; empty text goes away."""
    t = block.get("type")
    keep = {"thinking": ("type", "thinking", "signature"), "redacted_thinking": ("type", "data"),
            "text": ("type", "text"), "tool_use": ("type", "id", "name", "input")}.get(t)
    if keep is None or (t == "text" and not block.get("text", "").strip()):
        return None
    return {k: block[k] for k in keep if k in block}


def content(resp):
    return [b for b in (clean(x) for x in resp.get("content", [])) if b is not None]


def is_thinking(b):
    return b["type"] in ("thinking", "redacted_thinking")


def has_thinking(blocks):
    return any(is_thinking(b) and (b.get("signature") or b.get("data")) for b in blocks)


def calls(blocks):
    return [b["id"] for b in blocks if b["type"] == "tool_use"]


def result(call_id, ms):
    return {"type": "tool_result", "tool_use_id": call_id, "content": f"{ms} ms"}


def mask(value):
    if isinstance(value, dict):
        return {k: ("<masked>" if k in SECRET_KEYS else mask(v)) for k, v in value.items()}
    if isinstance(value, list):
        return [mask(v) for v in value]
    return value


def measure(name, messages, log):
    status, resp = post(messages)
    transforms = resp.get("input_transformations") or []
    dropped = sum(1 for t in transforms if t.get("type") == "thinking_dropped")
    blocks = content(resp) if status == 200 else []
    record = {"shape": name, "status": status, "thinking_dropped": dropped,
              "input_transformations": mask(transforms),
              "response_has_thinking": has_thinking(blocks),
              "response_types": [b["type"] for b in blocks]}
    if status != 200:
        record["error"] = mask(resp.get("error", resp))
    log.write(json.dumps(record) + "\n")
    log.flush()
    print(f"{name:32} | HTTP {status} | thinking_dropped={dropped} | "
          f"response thinks={record['response_has_thinking']} | "
          f"{json.dumps(record['input_transformations'])[:300]}")
    return status, blocks


def first_turn(prompt, need_calls, label):
    """A response with a signed thinking block and at least `need_calls` calls."""
    for attempt in range(1, TRIES + 1):
        status, resp = post([{"role": "user", "content": prompt}])
        blocks = content(resp) if status == 200 else []
        if status == 200 and has_thinking(blocks) and len(calls(blocks)) >= need_calls:
            return blocks
        print(f"{label}: attempt {attempt} not usable (HTTP {status}, thinks={has_thinking(blocks)}, "
              f"calls={len(calls(blocks))})")
    return None


def second_turn(q_msgs, label):
    """The natural second turn: thinking, then a call (`R2`)."""
    for attempt in range(1, TRIES + 1):
        status, resp = post(q_msgs)
        blocks = content(resp) if status == 200 else []
        if status == 200 and has_thinking(blocks) and calls(blocks):
            return blocks
        print(f"{label}: attempt {attempt} not usable (HTTP {status}, thinks={has_thinking(blocks)}, "
              f"calls={len(calls(blocks))})")
    return None


def with_next(name, messages, log):
    """Measure the shape, then the shape plus the answer R3 and one more turn."""
    for attempt in range(1, TRIES + 1):
        status, r3 = measure(name if attempt == 1 else f"{name} (retry {attempt})", messages, log)
        if status != 200:
            return
        if has_thinking(r3):
            break
        print(f"{name}: R3 has no thinking, try again")
    else:
        print(f"{name}_next: skipped, the model did not think in R3")
        return
    # A call in R3 needs its result before the next text.
    more = [result(c, 42) for c in calls(r3)] + [{"type": "text", "text": MORE}]
    measure(f"{name}_next", messages + [{"role": "assistant", "content": r3},
                                        {"role": "user", "content": more}], log)


def run(log, run_no):
    print(f"## run {run_no}, model {MODEL}")
    q = {"role": "user", "content": Q}
    r1 = first_turn(Q, 2, "R1")
    if r1 is None:
        print("R1: no usable first turn; stop this run")
        return
    results1 = [result(c, 20 + 10 * n) for n, c in enumerate(calls(r1))]
    print(f"R1 block types: {[b['type'] for b in r1]}")

    sources = {}
    r2 = second_turn([q, {"role": "assistant", "content": r1},
                      {"role": "user", "content": results1 + [{"type": "text", "text": NEXT_CALL}]}],
                     "R2 after_result")
    if r2 is None:
        print("after_result: the model did not think after the results; source skipped")
    else:
        sources["after_result"] = r2
        status, _ = measure("after_result natural", [
            q, {"role": "assistant", "content": r1},
            {"role": "user", "content": results1 + [{"type": "text", "text": NEXT_CALL}]},
            {"role": "assistant", "content": r2},
            {"role": "user", "content": [result(c, 99) for c in calls(r2)]},
        ], log)
    foreign = first_turn(FOREIGN_Q, 1, "R2 foreign")
    if foreign is None:
        print("foreign: no usable turn; source skipped")
    else:
        sources["foreign"] = foreign

    for label, r2 in sources.items():
        print(f"R2 {label} block types: {[b['type'] for b in r2]}")
        results = results1 + [result(c, 99) for c in calls(r2)]
        tail = {"role": "user", "content": results + [{"type": "text", "text": SUMMARY}]}
        keep = [q, {"role": "assistant", "content": r1 + r2}, tail]
        drop = [q, {"role": "assistant", "content": r1 + [b for b in r2 if not is_thinking(b)]}, tail]
        with_next(f"{label} joined_keep", keep, log)
        with_next(f"{label} joined_drop", drop, log)


def main():
    print(f"results: {OUT}")
    with open(OUT, "a") as log:
        for n in range(1, RUNS + 1):
            run(log, n)


if __name__ == "__main__":
    main()
