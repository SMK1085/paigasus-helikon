"""Print the tool-call shape of each raw body in out/, one line per event."""
import json
import pathlib
import struct
import sys

OUT = pathlib.Path(__file__).parent / "out"


def eventstream(raw):
    """Yield (event type, payload) for each frame. The CRCs are not checked."""
    at = 0
    while at < len(raw):
        total, headers = struct.unpack(">II", raw[at:at + 8])
        block, pos, kind = raw[at + 12:at + 12 + headers], 0, "?"
        while pos < len(block):
            size = block[pos]
            name = block[pos + 1:pos + 1 + size].decode()
            pos += 1 + size + 1
            length = struct.unpack(">H", block[pos:pos + 2])[0]
            value = block[pos + 2:pos + 2 + length].decode()
            pos += 2 + length
            if name == ":event-type":
                kind = value
        yield kind, raw[at + 12 + headers:at + total - 4].decode()
        at += total


def sse(raw):
    for frame in raw.decode().split("\n\n"):
        kind = ""
        for line in frame.split("\n"):
            if line.startswith("event:"):
                kind = line[6:].strip()
            elif line.startswith("data:"):
                yield kind, line[5:].strip()


for path in sorted(OUT.glob("*.raw")):
    if len(sys.argv) > 1 and sys.argv[1] not in path.name:
        continue
    raw = path.read_bytes()
    print(f"=== {path.stem} ({len(raw)} bytes, CRLF: {b'\r\n' in raw})")
    parse = eventstream if path.stem.startswith("bedrock") else sse
    for kind, data in parse(raw):
        if kind in ("", "?"):
            if data != "[DONE]":
                body = json.loads(data)
                choice = (body.get("choices") or [{}])[0]
                data = json.dumps([choice.get("delta"), choice.get("finish_reason"), body.get("usage")])
        print("  ", kind, data[:230])
