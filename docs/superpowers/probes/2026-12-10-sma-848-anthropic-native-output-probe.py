#!/usr/bin/env python3
"""SMA-848 live probe: direct Anthropic API, native structured output.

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
OUT = os.path.join(os.environ.get("PROBE_OUT") or tempfile.mkdtemp(prefix="sma848-"), "native-output-results.jsonl")
TARGETS = ["claude-sonnet-5-5", "claude-opus-5-5"]
CONTROLS = ["claude-haiku-5-5", "claude-sonnet-5"]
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


def fmt(schema):
    return {"format": {"type": "json_schema", "schema": schema}}


def post(body, beta=None):
    headers = {
        "x-api-key": KEY,
        "anthropic-version": "2023-06-01",
        "content-type": "application/json",
    }
    if beta:
        headers["anthropic-beta"] = beta
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers=headers, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=180) as r:
            raw = r.read().decode()
            rid = r.headers.get("request-id")
            status = r.status
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        rid = e.headers.get("request-id")
        status = e.code
    return status, rid, raw


def summarize(status, raw, stream):
    if status != 200:
        try:
            err = json.loads(raw).get("error", {})
            return {"error_type": err.get("type"), "message": err.get("message")}
        except Exception:
            return {"raw": raw[:500]}
    if not stream:
        v = json.loads(raw)
        texts = [b.get("text", "") for b in v.get("content", []) if b.get("type") == "text"]
        kinds = [b.get("type") for b in v.get("content", [])]
        text = "".join(texts)
        return {"stop_reason": v.get("stop_reason"), "blocks": kinds, "text": text[:400], "json_valid": valid(text)}
    # SSE: collect text deltas, block types, stop reason, in-stream errors
    text, kinds, stop, errors, delta_types = "", [], None, [], set()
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


def valid(text):
    try:
        json.loads(text)
        return True
    except Exception:
        return False


def run(label, model, body, beta=None):
    body = dict(body)
    body["model"] = model
    body.setdefault("max_tokens", 512)
    stream = bool(body.get("stream"))
    status, rid, raw = post(body, beta)
    rec = {"label": label, "model": model, "status": status, "request_id": rid, **summarize(status, raw, stream)}
    with open(OUT, "a") as f:
        f.write(json.dumps(rec) + "\n")
    short = rec.get("message") or f"stop={rec.get('stop_reason')} json={rec.get('json_valid')} blocks={rec.get('blocks')}"
    print(f"[{status}] {model:22} {label:45} {short}")
    time.sleep(0.5)
    return rec


def user(text=PROMPT):
    return [{"role": "user", "content": text}]


TOOL = {
    "name": "get_balance",
    "description": "Get the account balance.",
    "input_schema": {"type": "object", "properties": {"account": {"type": "string"}}, "required": ["account"]},
}
ANCHOR = {
    "name": "__paigasus_structured_output__",
    "description": "Return data matching the Txn schema.",
    "input_schema": TXN,
}
HISTORY = [
    {"role": "user", "content": "What is the balance of account A1? Then give it as a transaction."},
    {"role": "assistant", "content": [
        {"type": "tool_use", "id": "toolu_01", "name": "get_balance", "input": {"account": "A1"}}]},
    {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": "toolu_01", "content": "100 USD"},
        {"type": "text", "text": "Now give a transaction: deposit of that amount."}]},
]


def keyword_variants():
    base_props = lambda extra: {"type": "object", "properties": extra, "required": list(extra), "additionalProperties": False}
    return {
        "kw_minimum": base_props({"a": {"type": "integer", "minimum": 0}}),
        "kw_maximum": base_props({"a": {"type": "integer", "maximum": 10}}),
        "kw_exclusiveMinimum": base_props({"a": {"type": "number", "exclusiveMinimum": 0}}),
        "kw_exclusiveMaximum": base_props({"a": {"type": "number", "exclusiveMaximum": 10}}),
        "kw_multipleOf": base_props({"a": {"type": "integer", "multipleOf": 2}}),
        "kw_minItems_1": base_props({"a": {"type": "array", "items": {"type": "string"}, "minItems": 1}}),
        "kw_minItems_2": base_props({"a": {"type": "array", "items": {"type": "string"}, "minItems": 2}}),
        "kw_maxItems": base_props({"a": {"type": "array", "items": {"type": "string"}, "maxItems": 3}}),
        "kw_uniqueItems": base_props({"a": {"type": "array", "items": {"type": "string"}, "uniqueItems": True}}),
        "kw_prefixItems": base_props({"a": {"type": "array", "prefixItems": [{"type": "string"}]}}),
        "kw_not": base_props({"a": {"type": "string", "not": {"const": "x"}}}),
        "kw_if_then_else": base_props({"a": {"type": "string", "if": {"const": "x"}, "then": {}, "else": {}}}),
        "kw_oneOf": base_props({"a": {"oneOf": [{"type": "string"}, {"type": "integer"}]}}),
        "kw_anyOf": base_props({"a": {"anyOf": [{"type": "string"}, {"type": "integer"}]}}),
        "kw_allOf": base_props({"a": {"allOf": [{"type": "string"}]}}),
        "kw_enum": base_props({"a": {"type": "string", "enum": ["x", "y"]}}),
        "kw_const": base_props({"a": {"const": "x"}}),
        "kw_format_date": base_props({"a": {"type": "string", "format": "date"}}),
        "kw_format_uint32": base_props({"a": {"type": "integer", "format": "uint32"}}),
        "kw_pattern": base_props({"a": {"type": "string", "pattern": "^[a-z]+$"}}),
        "kw_minLength": base_props({"a": {"type": "string", "minLength": 1}}),
        "kw_maxLength": base_props({"a": {"type": "string", "maxLength": 5}}),
        "kw_nullable_type_array": base_props({"a": {"type": ["number", "null"]}}),
        "kw_nested_obj_no_addl": base_props({"a": {"type": "object", "properties": {"b": {"type": "string"}}, "required": ["b"]}}),
        "kw_top_no_addl": {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]},
        "kw_addl_true": {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"], "additionalProperties": True},
        "kw_addl_schema_map": base_props({"a": {"type": "object", "additionalProperties": {"type": "string"}}}),
        "kw_patternProperties": base_props({"a": {"type": "object", "patternProperties": {"^x": {"type": "string"}}, "additionalProperties": False}}),
        "kw_propertyNames": base_props({"a": {"type": "object", "propertyNames": {"pattern": "^x"}, "additionalProperties": False}}),
        "kw_defs_ref": {"$defs": {"T": TXN}, "type": "object", "properties": {"t": {"$ref": "#/$defs/T"}}, "required": ["t"], "additionalProperties": False},
        "kw_recursive_ref": {"$defs": {"N": {"type": "object", "properties": {"v": {"type": "string"}, "next": {"anyOf": [{"$ref": "#/$defs/N"}, {"type": "null"}]}}, "required": ["v", "next"], "additionalProperties": False}}, "$ref": "#/$defs/N"},
        "kw_schema_title_desc_default": {**TXN, "$schema": "https://json-schema.org/draft/2020-12/schema", "title": "Txn", "description": "A txn"},
        "kw_empty_schema": {},
        "kw_type_object_only": {"type": "object"},
        "kw_optional_property": {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "string"}}, "required": ["a"], "additionalProperties": False},
    }


def main():
    open(OUT, "w").close()
    models = TARGETS + CONTROLS

    print("== 1. Forced tool_choice (confirm the rejection text) ==")
    for m in models:
        for tc in ({"type": "any"}, {"type": "tool", "name": "get_balance"}):
            run(f"forced_{tc['type']}", m, {"messages": user(), "tools": [TOOL], "tool_choice": tc})

    print("== 2. Native output, streaming and non-streaming ==")
    for m in models:
        run("native_nonstream", m, {"messages": user(), "output_config": fmt(TXN)})
        run("native_stream", m, {"messages": user(), "output_config": fmt(TXN), "stream": True})

    print("== 3. Native output merged with effort ==")
    for m in TARGETS:
        run("native_plus_effort_low", m, {"messages": user(), "output_config": {**fmt(TXN), "effort": "low"}, "stream": True})

    print("== 4. Native output + adaptive thinking ==")
    for m in TARGETS:
        run("native_plus_adaptive_thinking", m, {"messages": user(), "output_config": fmt(TXN), "stream": True,
             "max_tokens": 2048, "thinking": {"type": "adaptive"}})

    print("== 5. Native output + user tool (tool_choice auto, and omitted) ==")
    for m in TARGETS:
        run("native_plus_tool_auto", m, {"messages": user(), "output_config": fmt(TXN), "tools": [TOOL],
             "tool_choice": {"type": "auto"}, "stream": True})
        run("native_plus_tool_no_choice", m, {"messages": user(), "output_config": fmt(TXN), "tools": [TOOL], "stream": True})

    print("== 6. Finalizing-turn shape: tool history ==")
    for m in TARGETS:
        run("history_no_tools", m, {"messages": HISTORY, "output_config": fmt(TXN), "stream": True})
        run("history_anchor_tool_no_choice", m, {"messages": HISTORY, "output_config": fmt(TXN), "tools": [ANCHOR], "stream": True})
        run("history_tool_choice_none_with_tools", m, {"messages": HISTORY, "output_config": fmt(TXN), "tools": [TOOL],
             "tool_choice": {"type": "none"}, "stream": True})

    print("== 7. tool_choice none + native, no history ==")
    for m in TARGETS:
        run("native_tool_choice_none", m, {"messages": user(), "output_config": fmt(TXN), "tools": [TOOL],
             "tool_choice": {"type": "none"}, "stream": True})

    print("== 8. Schema keyword support (Sonnet 5.5 only, non-streaming, 400 = rejected) ==")
    for label, schema in keyword_variants().items():
        run(label, "claude-sonnet-5-5", {"messages": user("Fill the schema with any valid example."),
             "output_config": fmt(schema), "max_tokens": 256})

    print(f"\nResults: {OUT}")


if __name__ == "__main__":
    main()
