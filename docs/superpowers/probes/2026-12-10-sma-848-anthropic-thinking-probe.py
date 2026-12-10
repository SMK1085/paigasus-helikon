#!/usr/bin/env python3
"""SMA-848 live probe 2: forced tool_choice with thinking, native output with the
crate's thinking body, tool_choice without tools, and schemars keywords.

Run:  ANTHROPIC_API_KEY=... python3 -I <this file>
Writes results to PROBE_OUT (default: a new private temp directory) and prints a summary.
The key is read from the environment only. It is never printed or written.
"""

import json
import os
import sys
import tempfile
import time
import urllib.error
import urllib.request

KEY = os.environ.get("ANTHROPIC_API_KEY")
if not KEY:
    sys.exit("ANTHROPIC_API_KEY is not set")

URL = "https://api.anthropic.com/v1/messages"
OUT = os.path.join(os.environ.get("PROBE_OUT") or tempfile.mkdtemp(prefix="sma848-2-"), "thinking-results.jsonl")
BINDING_BETA = "thinking-binding-controls-2026-08-01"
PROMPT = "Give a transaction: deposit of 100 USD."

TXN = {
    "type": "object",
    "properties": {
        "kind": {"type": "string", "enum": ["deposit", "withdrawal"]},
        "amount": {"type": "number"},
        "currency": {"type": "string"},
    },
    "required": ["kind", "amount", "currency"],
    "additionalProperties": False,
}
TOOL = {
    "name": "get_balance",
    "description": "Get the account balance.",
    "input_schema": {"type": "object", "properties": {"account": {"type": "string"}}, "required": ["account"]},
}
# The thinking body that the crate sends for ExtendedThinking::Adaptive (src/translate/mod.rs).
ADAPTIVE = {"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}


def fmt(schema):
    return {"format": {"type": "json_schema", "schema": schema}}


def user(text=PROMPT):
    return [{"role": "user", "content": text}]


def post(body, beta=None):
    headers = {"x-api-key": KEY, "anthropic-version": "2023-06-01", "content-type": "application/json"}
    if beta:
        headers["anthropic-beta"] = beta
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=300) as r:
            return r.status, r.headers.get("request-id"), r.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, e.headers.get("request-id"), e.read().decode()


def valid(text):
    try:
        json.loads(text)
        return True
    except Exception:
        return False


def summarize(status, raw):
    if status != 200:
        try:
            err = json.loads(raw).get("error", {})
            return {"error_type": err.get("type"), "message": err.get("message")}
        except Exception:
            return {"raw": raw[:500]}
    text, kinds, stop, delta_types, errors = "", [], None, set(), []
    for line in raw.splitlines():
        if not line.startswith("data:"):
            continue
        try:
            ev = json.loads(line[5:].strip())
        except Exception:
            continue
        t = ev.get("type")
        if t == "content_block_start":
            kinds.append(ev["content_block"].get("type"))
        elif t == "content_block_delta":
            d = ev["delta"]
            delta_types.add(d.get("type"))
            if d.get("type") == "text_delta":
                text += d.get("text", "")
        elif t == "message_delta":
            stop = ev["delta"].get("stop_reason")
        elif t == "error":
            errors.append(ev.get("error"))
    return {"stop_reason": stop, "blocks": kinds, "delta_types": sorted(delta_types),
            "text": text[:400], "json_valid": valid(text), "stream_errors": errors}


def run(label, model, body, beta=None):
    body = dict(body)
    body["model"] = model
    body["stream"] = True
    body.setdefault("max_tokens", 4096)
    status, rid, raw = post(body, beta)
    rec = {"label": label, "model": model, "status": status, "request_id": rid, **summarize(status, raw)}
    with open(OUT, "a") as f:
        f.write(json.dumps(rec) + "\n")
    short = rec.get("message") or f"stop={rec.get('stop_reason')} json={rec.get('json_valid')} blocks={rec.get('blocks')}"
    print(f"[{status}] {model:22} {label:44} {short}")
    time.sleep(0.5)
    return rec


def schemars_variants():
    obj = lambda props: {"type": "object", "properties": props, "required": list(props), "additionalProperties": False}
    return {
        "kw_default": obj({"a": {"type": "string", "default": "x"}}),
        "kw_examples": obj({"a": {"type": "string", "examples": ["x"]}}),
        "kw_definitions_ref": {"definitions": {"T": TXN}, **obj({"t": {"$ref": "#/definitions/T"}})},
        "kw_deprecated": obj({"a": {"type": "string", "deprecated": True}}),
        "kw_readOnly": obj({"a": {"type": "string", "readOnly": True}}),
        "kw_writeOnly": obj({"a": {"type": "string", "writeOnly": True}}),
        "kw_nullable_object": obj({"a": {"type": ["object", "null"], "properties": {"b": {"type": "string"}},
                                         "required": ["b"], "additionalProperties": False}}),
        "kw_option_struct_anyof_null": {"$defs": {"S": obj({"b": {"type": "string"}})},
                                        **obj({"a": {"anyOf": [{"$ref": "#/$defs/S"}, {"type": "null"}]}})},
        "kw_format_double": obj({"a": {"type": "number", "format": "double"}}),
        "kw_format_int64": obj({"a": {"type": "integer", "format": "int64"}}),
        "kw_format_uint8": obj({"a": {"type": "integer", "format": "uint8"}}),
        "kw_if_then_nested_object": obj({"a": {"type": "string", "if": {"const": "x"},
                                               "then": {"type": "string"}, "else": {"type": "string"}}}),
    }


def main():
    open(OUT, "w").close()

    print("== A. Forced tool_choice with thinking on (rejection text) ==")
    for m in ["claude-haiku-5-5", "claude-sonnet-5", "claude-sonnet-4-6"]:
        for tc in ({"type": "any"}, {"type": "tool", "name": "get_balance"}):
            run(f"forced_{tc['type']}_adaptive", m, {"messages": user(), "tools": [TOOL], "tool_choice": tc,
                "thinking": ADAPTIVE}, BINDING_BETA)
    for tc in ({"type": "any"}, {"type": "tool", "name": "get_balance"}):
        run(f"forced_{tc['type']}_enabled", "claude-haiku-4-5", {"messages": user(), "tools": [TOOL],
            "tool_choice": tc, "thinking": {"type": "enabled", "budget_tokens": 1024}})

    print("== B. Native output with the crate's thinking body ==")
    for m in ["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5", "claude-sonnet-5", "claude-sonnet-4-6"]:
        run("native_adaptive_binding_effort_max", m, {"messages": user(), "thinking": ADAPTIVE,
            "output_config": {**fmt(TXN), "effort": "max"}}, BINDING_BETA)
    run("native_enabled", "claude-haiku-4-5", {"messages": user(), "output_config": fmt(TXN),
        "thinking": {"type": "enabled", "budget_tokens": 1024}})

    print("== C. Forced tool_choice without thinking on Opus 5 and Fable ==")
    for m in ["claude-opus-5", "claude-fable-5-2"]:
        for tc in ({"type": "any"}, {"type": "tool", "name": "get_balance"}):
            run(f"forced_{tc['type']}", m, {"messages": user(), "tools": [TOOL], "tool_choice": tc})

    print("== D. Native output with tool_choice and no tools ==")
    for tc in ({"type": "auto"}, {"type": "none"}):
        run(f"native_tool_choice_{tc['type']}_no_tools", "claude-sonnet-5-5",
            {"messages": user(), "output_config": fmt(TXN), "tool_choice": tc})

    print("== E. schemars keywords (Sonnet 5.5) ==")
    for label, schema in schemars_variants().items():
        run(label, "claude-sonnet-5-5", {"messages": user("Fill the schema with any valid example."),
            "output_config": fmt(schema), "max_tokens": 1024})

    print(f"\nResults: {OUT}")


if __name__ == "__main__":
    main()
