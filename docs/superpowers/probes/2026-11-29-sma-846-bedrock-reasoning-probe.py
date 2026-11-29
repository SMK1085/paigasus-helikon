#!/usr/bin/env python3
"""SMA-846 live probe: Bedrock Converse reasoning blocks in a tool loop.

Reads AWS_PROFILE, AWS_DEFAULT_REGION, SONNET_MODEL, HAIKU_MODEL from the environment.
Never prints signatures, redacted bytes or account ids. It prints lengths and SHA-256
prefixes only. Raw captures go to PROBE_OUT (default: a new private temp directory).

Usage: python probe.py [group ...]
  groups: multiround settings stream roundtrip_sonnet roundtrip_haiku redacted prefix history all
"""
import copy
import hashlib
import json
import os
import re
import sys
import tempfile

import boto3
from botocore.config import Config
from botocore.exceptions import ClientError

PROFILE = os.environ.get("AWS_PROFILE", "maip-dev-admin")
REGION = os.environ.get("AWS_DEFAULT_REGION", "us-east-1")
SONNET = os.environ.get("SONNET_MODEL", "us.anthropic.claude-sonnet-5-5")
HAIKU = os.environ.get("HAIKU_MODEL", "us.anthropic.claude-haiku-4-5-20251001-v1:0")
BETA = "thinking-binding-controls-2026-08-01"
TRIGGER = ("ANTHROPIC_MAGIC_STRING_TRIGGER_REDACTED_THINKING_46C9A13E193C177646C7398A98432ECC"
           "CE4C1253D5E2D82641AC0E52CC2876CB")

os.umask(0o077)
OUT = os.environ.get("PROBE_OUT") or tempfile.mkdtemp(prefix="sma-846-probe.")
os.makedirs(OUT, exist_ok=True)

client = boto3.Session(profile_name=PROFILE, region_name=REGION).client(
    "bedrock-runtime", config=Config(read_timeout=300, retries={"max_attempts": 1}))

TOOLS = {"tools": [{"toolSpec": {
    "name": "get_weather", "description": "Get the current weather for a city.",
    "inputSchema": {"json": {"type": "object", "properties": {"city": {"type": "string"}},
                             "required": ["city"]}}}}]}
PROMPT = "What is the weather in Paris? Use the get_weather tool. Think carefully before you call it."
SYSTEM_A = [{"text": "You are a terse weather assistant."}]
SYSTEM_B = [{"text": "You are a verbose pirate who answers weather questions."}]

ADAPT = {"thinking": {"type": "adaptive"}, "output_config": {"effort": "max"}}
ENABLED = {"thinking": {"type": "enabled", "budget_tokens": 2048}}
BIND = {"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}

RESULTS = []
MAXTOK = "default"  # "default" -> 8000, None -> omit, int -> that value
TOOL_CHOICE = None
OUTPUT_CONFIG = None


def sha(b):
    if isinstance(b, str):
        b = b.encode()
    return hashlib.sha256(b).hexdigest()[:8]


def summarize(content):
    out = []
    for b in content:
        if "reasoningContent" in b:
            r = b["reasoningContent"]
            if "reasoningText" in r:
                t = r["reasoningText"]
                out.append(f"reasoning(text_len={len(t.get('text', ''))},sig_len={len(t.get('signature', '') or '')})")
            elif "redactedContent" in r:
                out.append(f"redacted(len={len(r['redactedContent'])})")
        elif "toolUse" in b:
            out.append("toolUse")
        elif "text" in b:
            out.append(f"text(len={len(b['text'])})")
        else:
            out.append("other:" + ",".join(b.keys()))
    return out


def has_reasoning(content):
    return any("reasoningContent" in b for b in content)


def build(model, messages, system, extra, tools=True, max_tokens=8000):
    kw = {"modelId": model, "messages": messages}
    mt = MAXTOK if MAXTOK != "default" else max_tokens
    if mt is not None:
        kw["inferenceConfig"] = {"maxTokens": mt}
    if system:
        kw["system"] = system
    if tools:
        kw["toolConfig"] = copy.deepcopy(TOOLS)
        if TOOL_CHOICE:
            kw["toolConfig"]["toolChoice"] = TOOL_CHOICE
    if OUTPUT_CONFIG:
        kw["outputConfig"] = OUTPUT_CONFIG
    if extra:
        kw["additionalModelRequestFields"] = extra
    return kw


def run(model, messages, system, extra, stream=False, tools=True):
    """Return dict: status, err, stop, content, usage, events."""
    kw = build(model, messages, system, extra, tools)
    r = {"status": 200, "err": None, "stop": None, "content": [], "usage": None, "events": [], "resp_keys": []}
    try:
        if not stream:
            resp = client.converse(**kw)
            r["content"] = resp["output"]["message"]["content"]
            r["stop"] = resp["stopReason"]
            r["usage"] = resp.get("usage", {}).get("inputTokens")
            r["resp_keys"] = sorted(k for k in resp if k != "ResponseMetadata")
            r["extra_resp"] = resp.get("additionalModelResponseFields")
        else:
            resp = client.converse_stream(**kw)
            blocks = {}
            for ev in resp["stream"]:
                k = next(iter(ev))
                v = ev[k]
                idx = v.get("contentBlockIndex")
                if k == "contentBlockStart":
                    r["events"].append(f"start[{idx}]:{','.join(v['start'].keys())}")
                    st = v["start"]
                    if "toolUse" in st:
                        blocks[idx] = {"toolUse": {"toolUseId": st["toolUse"]["toolUseId"],
                                                   "name": st["toolUse"]["name"], "_j": ""}}
                elif k == "contentBlockDelta":
                    d = v["delta"]
                    if "reasoningContent" in d:
                        rc = d["reasoningContent"]
                        kind = next(iter(rc))
                        n = len(rc[kind])
                        r["events"].append(f"delta[{idx}]:reasoning.{kind}({n})")
                        b = blocks.setdefault(idx, {"reasoningContent": {}})
                        rcb = b["reasoningContent"]
                        if kind == "text":
                            rcb.setdefault("reasoningText", {"text": "", "signature": ""})["text"] += rc["text"]
                        elif kind == "signature":
                            rcb.setdefault("reasoningText", {"text": "", "signature": ""})["signature"] += rc["signature"]
                        elif kind == "redactedContent":
                            rcb["redactedContent"] = rcb.get("redactedContent", b"") + rc["redactedContent"]
                    elif "text" in d:
                        r["events"].append(f"delta[{idx}]:text({len(d['text'])})")
                        blocks.setdefault(idx, {"text": ""})["text"] += d["text"]
                    elif "toolUse" in d:
                        r["events"].append(f"delta[{idx}]:toolUse.input({len(d['toolUse']['input'])})")
                        blocks[idx]["toolUse"]["_j"] += d["toolUse"]["input"]
                    else:
                        r["events"].append(f"delta[{idx}]:{','.join(d.keys())}")
                elif k == "contentBlockStop":
                    r["events"].append(f"stop[{idx}]")
                elif k == "messageStart":
                    r["events"].append("messageStart")
                elif k == "messageStop":
                    r["stop"] = v["stopReason"]
                    r["events"].append(f"messageStop:{v['stopReason']}" +
                                       (f" extra_keys={list(v['additionalModelResponseFields'].keys())}"
                                        if v.get("additionalModelResponseFields") else ""))
                elif k == "metadata":
                    r["usage"] = v.get("usage", {}).get("inputTokens")
                    r["events"].append("metadata")
                else:
                    r["events"].append(f"{k}:{v}"[:200])
            content = []
            for i in sorted(blocks):
                b = blocks[i]
                if "toolUse" in b:
                    j = b["toolUse"].pop("_j")
                    b["toolUse"]["input"] = json.loads(j) if j else {}
                content.append(b)
            r["content"] = content
    except ClientError as e:
        r["status"] = e.response["ResponseMetadata"]["HTTPStatusCode"]
        r["err"] = e.response["Error"]["Code"] + ": " + mask_account(e.response["Error"]["Message"])[:300]
    except Exception as e:  # stream-level errors
        r["status"] = -1
        r["err"] = f"{type(e).__name__}: {mask_account(str(e))[:300]}"
    return r


def record(name, model, r, note=""):
    row = {"variant": name, "model": model.split(".")[-1][:28], "status": r["status"], "err": r["err"],
           "stop": r["stop"], "blocks": summarize(r["content"]), "thinks": has_reasoning(r["content"]),
           "input_tokens": r["usage"], "note": note}
    RESULTS.append(row)
    print(json.dumps(row, default=str), flush=True)
    with open(os.path.join(OUT, "raw.jsonl"), "a") as f:
        f.write(json.dumps({**row, "events": r["events"]}, default=str) + "\n")
    return r


def tool_result_msg(content):
    res = []
    for b in content:
        if "toolUse" in b:
            name = b["toolUse"]["name"]
            txt = {"lookup_order": "customer_id=C-4471, total=129.90 EUR",
                   "lookup_customer": "name=A. Example, tier=gold, country=DE"}.get(name, "18 C, light rain")
            res.append({"toolResult": {"toolUseId": b["toolUse"]["toolUseId"],
                                       "content": [{"text": txt}]}})
    return {"role": "user", "content": res}


def turn1(model, extra, system=SYSTEM_A, stream=True, name=None, prompt=PROMPT):
    msgs = [{"role": "user", "content": [{"text": prompt}]}]
    r = run(model, msgs, system, extra, stream=stream)
    if name:
        record(name, model, r)
    return msgs, r


def good_turn1(model, extra, system=SYSTEM_A, tries=4, prompt=PROMPT):
    """Retry until turn 1 has a reasoning block and a toolUse."""
    for _ in range(tries):
        msgs, r = turn1(model, extra, system, prompt=prompt)
        c = r["content"]
        if r["status"] == 200 and has_reasoning(c) and any("toolUse" in b for b in c):
            return msgs, r
    return None, r


def turn2(name, model, msgs, content, extra, system=SYSTEM_A, note="", tools=True):
    m2 = msgs + [{"role": "assistant", "content": content}, tool_result_msg(content)]
    r = run(model, m2, system, extra)
    return record(name, model, r, note)


# --- mutations of the assistant content ---
def m_none(c): return copy.deepcopy(c)
def m_strip(c): return [b for b in copy.deepcopy(c) if "reasoningContent" not in b]


def m_badsig(c):
    c = copy.deepcopy(c)
    for b in c:
        t = b.get("reasoningContent", {}).get("reasoningText")
        if t and t.get("signature"):
            s = t["signature"]
            t["signature"] = s[:-4] + ("AAAA" if not s.endswith("AAAA") else "BBBB")
            break
    return c


def m_tool_first(c):
    c = copy.deepcopy(c)
    tools = [b for b in c if "toolUse" in b]
    rest = [b for b in c if "toolUse" not in b]
    return tools + rest


def m_text_changed(c):
    c = copy.deepcopy(c)
    for b in c:
        t = b.get("reasoningContent", {}).get("reasoningText")
        if t:
            t["text"] = "I changed this thinking text. " + t["text"][:20]
    return c


def m_empty_text(c):
    c = copy.deepcopy(c)
    for b in c:
        t = b.get("reasoningContent", {}).get("reasoningText")
        if t:
            t["text"] = ""
    return c


def g_settings():
    print("## settings")
    base = [{"role": "user", "content": [{"text": PROMPT}]}]
    for i in range(3):
        r = run(SONNET, base, SYSTEM_A, None, stream=True)
        record(f"Q2 sonnet no thinking field try{i+1}", SONNET, r)
    record("Q3 sonnet adaptive+effort max", SONNET, run(SONNET, base, SYSTEM_A, ADAPT))
    record("Q3b sonnet adaptive only (no effort)", SONNET,
           run(SONNET, base, SYSTEM_A, {"thinking": {"type": "adaptive"}}))
    record("Q4 sonnet enabled", SONNET, run(SONNET, base, SYSTEM_A, ENABLED))
    record("Q5 haiku4.5 enabled 2048", HAIKU, run(HAIKU, base, SYSTEM_A, ENABLED))
    record("Q6a sonnet block_binding no beta", SONNET,
           run(SONNET, base, SYSTEM_A, {"thinking": BIND, "output_config": {"effort": "max"}}))
    record("Q6b sonnet block_binding + anthropic_beta", SONNET,
           run(SONNET, base, SYSTEM_A, {"thinking": BIND, "output_config": {"effort": "max"},
                                        "anthropic_beta": [BETA]}))
    record("Q6c sonnet anthropic_beta only (adaptive)", SONNET,
           run(SONNET, base, SYSTEM_A, {**ADAPT, "anthropic_beta": [BETA]}))


def g_stream():
    print("## stream")
    for model, extra, nm in [(SONNET, ADAPT, "sonnet adaptive max"), (HAIKU, ENABLED, "haiku enabled")]:
        for i in range(2):
            msgs, r = turn1(model, extra)
            record(f"Q1 stream {nm} try{i+1}", model, r)
            print("  events:", " | ".join(r["events"]))
            for b in r["content"]:
                t = b.get("reasoningContent", {}).get("reasoningText")
                if t:
                    print(f"  sig sha={sha(t['signature'])} len={len(t['signature'])} text_len={len(t['text'])}")


ROUND = [("Q7 unchanged", m_none, ADAPT), ("Q8 reasoning removed", m_strip, ADAPT),
         ("Q9 sig changed", m_badsig, ADAPT), ("Q10 toolUse before reasoning", m_tool_first, ADAPT),
         ("Q11 text changed", m_text_changed, ADAPT), ("Q12 empty text valid sig", m_empty_text, ADAPT),
         ("Q15 unchanged, thinking omitted", m_none, None)]


def roundtrip(model, extra, label):
    print("## roundtrip", label)
    msgs, r1 = good_turn1(model, extra)
    if not msgs:
        print("no usable turn 1 for", label, r1["status"], r1["err"])
        record(f"{label} turn1 unusable", model, r1)
        return None, None
    c = r1["content"]
    print("  turn1 blocks:", summarize(c))
    for nm, mut, ex in ROUND:
        e = extra if ex is not None else None
        # for the "omitted" variant, send no thinking field at all
        turn2(f"{label} {nm}", model, msgs, mut(c), e)
    return msgs, c


def g_roundtrip_sonnet():
    roundtrip(SONNET, ADAPT, "sonnet")


def g_roundtrip_haiku():
    roundtrip(HAIKU, ENABLED, "haiku")


def g_redacted():
    print("## redacted (haiku enabled, trigger string)")
    prompt = TRIGGER + "\nWhat is the weather in Paris? Use the get_weather tool."
    msgs, r = good_turn1(HAIKU, ENABLED, prompt=prompt)
    if not msgs:
        record("Q13 redacted turn1 unusable", HAIKU, r)
        print("  events:", " | ".join(r["events"]))
        return
    record("Q13 redacted turn1", HAIKU, r)
    print("  events:", " | ".join(r["events"]))
    for b in r["content"]:
        rc = b.get("reasoningContent", {})
        if "redactedContent" in rc:
            print(f"  redacted sha={sha(rc['redactedContent'])} len={len(rc['redactedContent'])}")
    turn2("Q13 redacted sent back unchanged", HAIKU, msgs, m_none(r["content"]), ENABLED)
    turn2("Q13b redacted removed", HAIKU, msgs, m_strip(r["content"]), ENABLED)


def g_prefix():
    print("## prefix check (sonnet)")
    msgs, r = good_turn1(SONNET, ADAPT)
    if not msgs:
        record("Q16 turn1 unusable", SONNET, r)
        return
    c = r["content"]
    turn2("Q16a system changed, no block_binding", SONNET, msgs, m_none(c), ADAPT, system=SYSTEM_B)
    bound = {"thinking": BIND, "output_config": {"effort": "max"}, "anthropic_beta": [BETA]}
    turn2("Q16b system changed, block_binding+beta", SONNET, msgs, m_none(c), bound, system=SYSTEM_B)
    turn2("Q16c system changed, thinking omitted", SONNET, msgs, m_none(c), None, system=SYSTEM_B)
    turn2("Q16d system same control", SONNET, msgs, m_none(c), ADAPT)


def g_history():
    print("## history (turn 3 and final-answer history)")
    for model, extra, label in [(SONNET, ADAPT, "sonnet"), (HAIKU, ENABLED, "haiku")]:
        msgs, r1 = good_turn1(model, extra)
        if not msgs:
            record(f"Q17 {label} turn1 unusable", model, r1)
            continue
        c1 = r1["content"]
        m2 = msgs + [{"role": "assistant", "content": c1}, tool_result_msg(c1)]
        r2 = run(model, m2, SYSTEM_A, extra, stream=True)
        record(f"Q17 {label} turn2 (streamed, blocks kept)", model, r2)
        c2 = r2["content"]
        if r2["status"] != 200:
            continue
        # Q18: final answer in history; is c2 plain text?
        for nm, f1, f2 in [("both turns kept", m_none, m_none), ("turn1 stripped, final kept", m_strip, m_none),
                           ("all stripped", m_strip, m_strip)]:
            if any("toolUse" in b for b in c2):
                # model called the tool again; send a result and continue the loop
                m3 = m2 + [{"role": "assistant", "content": f2(c2)}, tool_result_msg(c2)]
                m3[1]["content"] = f1(c1)
                tag = "Q17 turn3 (turn2 was tool call)"
            else:
                m3 = m2 + [{"role": "assistant", "content": f2(c2)},
                           {"role": "user", "content": [{"text": "Thanks. And in Berlin? Use the tool."}]}]
                m3[1]["content"] = f1(c1)
                tag = "Q18 final answer then new user msg"
            record(f"{tag} {label}: {nm}", model, run(model, m3, SYSTEM_A, extra))
        # Q14: assistant message of only reasoning blocks then user text
        only = [b for b in c1 if "reasoningContent" in b]
        m14 = [msgs[0], {"role": "assistant", "content": only},
               {"role": "user", "content": [{"text": "Continue."}]}]
        record(f"Q14 {label} reasoning-only assistant msg then user text", model,
               run(model, m14, SYSTEM_A, extra))


MR_TOOLS = {"tools": [
    {"toolSpec": {"name": "lookup_order", "description": "Look up an order by id. Returns the customer id.",
                  "inputSchema": {"json": {"type": "object", "properties": {"order_id": {"type": "string"}},
                                           "required": ["order_id"]}}}},
    {"toolSpec": {"name": "lookup_customer", "description": "Look up a customer by customer id.",
                  "inputSchema": {"json": {"type": "object", "properties": {"customer_id": {"type": "string"}},
                                           "required": ["customer_id"]}}}}]}
MR_PROMPT = ("First look up order O-1001. Then use the customer id from the result to look up the "
             "customer. Think carefully before each call. Finally tell me the customer tier.")
INTER = ["interleaved-thinking-2025-05-14"]


def calls(c, name):
    return any(b.get("toolUse", {}).get("name") == name for b in c)


def rsum(c):
    for b in c:
        t = b.get("reasoningContent", {}).get("reasoningText")
        if t:
            return f"text={len(t['text'])},sig={len(t['signature'])}"
        if "redactedContent" in b.get("reasoningContent", {}):
            return "redacted"
    return "none"


def mr_row(tag, r):
    return {"v": tag, "status": r["status"], "err": r["err"], "thinks": has_reasoning(r["content"]),
            "reasoning": rsum(r["content"]), "stop": r["stop"], "second_tool": calls(r["content"], "lookup_customer"),
            "in_tokens": r["usage"], "blocks": summarize(r["content"])}


def move_reasoning_after_text(c):
    c = copy.deepcopy(c)
    r = [b for b in c if "reasoningContent" in b]
    o = [b for b in c if "reasoningContent" not in b]
    return [{"text": "Looking up the order."}] + r + o


def g_multiround():
    # Use the multiround tools only in this group. Restore the weather tool
    # for the later groups of an `all` run.
    global TOOLS
    saved = TOOLS
    TOOLS = MR_TOOLS
    try:
        _multiround()
    finally:
        TOOLS = saved


def _multiround():
    print("## multiround")
    cfgs = [("A sonnet kept", SONNET, ADAPT, m_none),
            ("B sonnet removed", SONNET, ADAPT, m_strip),
            ("C sonnet bind+beta kept", SONNET, {"thinking": BIND, "output_config": {"effort": "max"},
                                                 "anthropic_beta": [BETA]}, m_none),
            ("D haiku kept", HAIKU, ENABLED, m_none),
            ("E haiku removed", HAIKU, ENABLED, m_strip),
            ("F haiku interleaved kept", HAIKU, {**ENABLED, "anthropic_beta": INTER}, m_none),
            ("G haiku interleaved removed", HAIKU, {**ENABLED, "anthropic_beta": INTER}, m_strip)]
    did3 = set()
    for tag, model, extra, mut in cfgs:
        for i in range(3):
            msgs, r1 = good_turn1(model, extra, prompt=MR_PROMPT)
            if not msgs:
                print(json.dumps({"v": tag, "try": i + 1, "turn1": "unusable", "status": r1["status"], "err": r1["err"]}))
                continue
            c1 = r1["content"]
            m2 = msgs + [{"role": "assistant", "content": mut(c1)}, tool_result_msg(c1)]
            r2 = run(model, m2, SYSTEM_A, extra)
            row = mr_row(f"{tag} try{i+1}", r2)
            row["turn1"] = rsum(c1)
            print(json.dumps(row, default=str), flush=True)
            if tag[0] == "A" and i == 0:
                # Q-order: reasoning after a text block
                m2o = msgs + [{"role": "assistant", "content": move_reasoning_after_text(c1)}, tool_result_msg(c1)]
                print(json.dumps(mr_row("A-order reasoning after text", run(model, m2o, SYSTEM_A, extra)), default=str), flush=True)
            if tag[0] in "AF" and tag not in did3 and r2["status"] == 200 and calls(r2["content"], "lookup_customer"):
                did3.add(tag)
                c2 = r2["content"]
                m3 = m2[:1] + [{"role": "assistant", "content": c1}, m2[2], {"role": "assistant", "content": c2},
                               tool_result_msg(c2)]
                print(json.dumps(mr_row(f"{tag} TURN3 (turns 1+2 kept)", run(model, m3, SYSTEM_A, extra)), default=str), flush=True)


def g_interactions():
    global TOOL_CHOICE, OUTPUT_CONFIG
    print("## interactions")
    base = [{"role": "user", "content": [{"text": PROMPT}]}]
    schema = json.dumps({"type": "object", "properties": {"city": {"type": "string"}, "ok": {"type": "boolean"}},
                         "required": ["city", "ok"], "additionalProperties": False})
    sfmt = {"textFormat": {"type": "json_schema", "structure": {"jsonSchema": {"schema": schema, "name": "answer"}}}}
    jprompt = [{"role": "user", "content": [{"text": "Think carefully, then answer: is Paris in France? Return the city and ok."}]}]
    cases = [(SONNET, ADAPT, "adaptive+max"), (HAIKU, ENABLED, "enabled2048")]
    for model, extra, lab in cases:
        OUTPUT_CONFIG, TOOL_CHOICE = sfmt, None
        r = run(model, jprompt, SYSTEM_A, extra, tools=False)
        row = record(f"Q1/2 outputConfig json_schema + {lab}", model, r)
        txt = [b["text"] for b in r["content"] if "text" in b]
        if txt:
            try:
                json.loads(txt[0]); print("  valid JSON: True")
            except Exception:
                print("  valid JSON: False")
        OUTPUT_CONFIG = None
        for nm, tc in [("tool get_weather", {"tool": {"name": "get_weather"}}), ("any", {"any": {}}),
                       ("auto", {"auto": {}})]:
            TOOL_CHOICE = tc
            record(f"Q3/4 toolChoice {nm} + {lab}", model, run(model, base, SYSTEM_A, extra))
        TOOL_CHOICE = None
    plain = [{"role": "user", "content": [{"text": "Is Paris in France? One word."}]}]
    for model in (SONNET, HAIKU):
        record("Q5 additionalFields output_config.effort=high, no thinking", model,
               run(model, plain, SYSTEM_A, {"output_config": {"effort": "high"}}, tools=False))
    OUTPUT_CONFIG = {"effort": "high"}
    for model in (SONNET, HAIKU):
        record("Q5b native outputConfig.effort=high, no thinking", model, run(model, plain, SYSTEM_A, None, tools=False))
    OUTPUT_CONFIG = None


def compress(ev):
    out = []
    for e in ev:
        k = e.split("(")[0]
        if out and out[-1][0] == k:
            out[-1][1] += 1
        else:
            out.append([k, 1])
    return " | ".join(f"{k}x{n}" if n > 1 else k for k, n in out)


def g_followup():
    global MAXTOK, TOOLS
    print("## followup (all streamed)")
    FP = "Say in one short sentence what you will do, then call the get_weather tool for Paris. Think first."
    S2 = {"thinking": {"type": "adaptive"}, "output_config": {"effort": "max"}}

    def t1(model, extra, tries=5):
        for _ in range(tries):
            msgs, r = turn1(model, extra, prompt=FP)
            c = r["content"]
            if r["status"] == 200 and has_reasoning(c) and any("text" in b for b in c) and any("toolUse" in b for b in c):
                return msgs, r
        return msgs, r

    def s2(name, model, msgs, content, extra, system=SYSTEM_A):
        m2 = msgs + [{"role": "assistant", "content": content}, tool_result_msg(content)]
        r = record(name, model, run(model, m2, system, extra, stream=True))
        return r

    h_msgs, h1 = t1(HAIKU, ENABLED)
    record("Q1 haiku turn1 reasoning+text+toolUse (streamed)", HAIKU, h1)
    print("  events:", compress(h1["events"]))
    s_msgs, s1 = t1(SONNET, S2)
    record("Q1b sonnet turn1 (streamed)", SONNET, s1)
    print("  events:", compress(s1["events"]))
    # Q2
    r = s2("Q2 sonnet turn2 streamed kept", SONNET, s_msgs, m_none(s1["content"]), S2); print("  events:", compress(r["events"]))
    r = s2("Q2 haiku turn2 streamed kept", HAIKU, h_msgs, m_none(h1["content"]), ENABLED); print("  events:", compress(r["events"]))
    # Q3
    s2("Q3 sonnet tool_choice none + thinking, kept", SONNET, s_msgs, m_none(s1["content"]),
       {**S2, "tool_choice": {"type": "none"}})
    s2("Q3 haiku tool_choice none + thinking, kept", HAIKU, h_msgs, m_none(h1["content"]),
       {**ENABLED, "tool_choice": {"type": "none"}})
    # Q4
    base = [{"role": "user", "content": [{"text": PROMPT}]}]
    MAXTOK = None
    record("Q4a haiku enabled 2048, no maxTokens", HAIKU, run(HAIKU, base, SYSTEM_A, ENABLED, stream=True))
    record("Q4b haiku enabled 16000, no maxTokens", HAIKU,
           run(HAIKU, base, SYSTEM_A, {"thinking": {"type": "enabled", "budget_tokens": 16000}}, stream=True))
    MAXTOK = 1024
    record("Q4c haiku enabled 2048, maxTokens 1024", HAIKU, run(HAIKU, base, SYSTEM_A, ENABLED, stream=True))
    MAXTOK = "default"
    # Q5
    def ws(c):
        c = copy.deepcopy(c)
        r = [b for b in c if "reasoningContent" in b]
        return r + [{"text": "\n\n"}] + [b for b in c if "toolUse" in b]
    s_only, sr = good_turn1(SONNET, S2)
    if s_only:
        s2("Q5 sonnet [reasoning, text '\\n\\n', toolUse]", SONNET, s_only, ws(sr["content"]), S2)
    h_only, hr = good_turn1(HAIKU, ENABLED)
    if h_only:
        s2("Q5 haiku [reasoning, text '\\n\\n', toolUse]", HAIKU, h_only, ws(hr["content"]), ENABLED)
    # Q6
    GL = "global.anthropic.claude-sonnet-5-5"
    s2("Q6a sonnet blocks from us.* sent to global.*", GL, s_msgs, m_none(s1["content"]), S2)
    s2("Q6b haiku blocks sent to sonnet 5.5 adaptive/max", SONNET, h_msgs, m_none(h1["content"]), S2)
    # Q7
    base = [{"role": "user", "content": [{"text": PROMPT}]}]
    bound = {"thinking": BIND, "output_config": {"effort": "max"}, "anthropic_beta": [BETA]}
    for m in ("us.anthropic.claude-sonnet-4-6", "us.anthropic.claude-opus-4-6-v1"):
        r = record("Q7 adaptive+max+block_binding+beta", m, run(m, base, SYSTEM_A, bound, stream=True))
        if r["status"] != 200:
            record("Q7b adaptive+max only", m, run(m, base, SYSTEM_A, S2, stream=True))
            record("Q7c enabled 2048", m, run(m, base, SYSTEM_A, ENABLED, stream=True))


def mask_account(model_id):
    """Mask the 12-digit account id of an ARN model id for the log."""
    return re.sub(r":\d{12}:", ":************:", model_id)


GROUPS = {"followup": g_followup, "interactions": g_interactions, "multiround": g_multiround, "settings": g_settings, "stream": g_stream, "roundtrip_sonnet": g_roundtrip_sonnet,
          "roundtrip_haiku": g_roundtrip_haiku, "redacted": g_redacted, "prefix": g_prefix,
          "history": g_history}

if __name__ == "__main__":
    sel = sys.argv[1:] or ["all"]
    if "all" in sel:
        sel = list(GROUPS)
    print(f"models: sonnet={mask_account(SONNET)} haiku={mask_account(HAIKU)} region={REGION} out={OUT}")
    for g in sel:
        GROUPS[g]()
    print(f"## done: {len(RESULTS)} requests")
