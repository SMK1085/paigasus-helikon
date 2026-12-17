import json, sys
for path in sys.argv[1:]:
    print("=====", path.split("/")[-1])
    for i, line in enumerate(l for l in open(path) if l.startswith("data:")):
        p = line[5:].strip()
        if p == "[DONE]": print(i, "[DONE]"); continue
        try: c = json.loads(p)
        except Exception: print(i, "unparsed"); continue
        parts = []
        for ch in c.get("choices", []):
            d = ch.get("delta", {})
            if d.get("content"): parts.append("content=%r" % d["content"][:40])
            for k in ("reasoning_content", "reasoning"):
                if d.get(k): parts.append("%s=%r" % (k, d[k][:40]))
            for t in d.get("tool_calls") or []:
                f = t.get("function", {})
                parts.append("tc[i%s name=%r args=%r]" % (t.get("index"), f.get("name"), (f.get("arguments") or "")[:20]))
            if ch.get("finish_reason"): parts.append("finish=%s" % ch["finish_reason"])
        if c.get("usage"): parts.append("USAGE")
        print(i, " ".join(parts) or "-")
