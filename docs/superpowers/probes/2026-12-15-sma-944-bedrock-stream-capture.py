"""Capture raw Bedrock ConverseStream responses and read every frame header.

Purpose: make live calls to the Bedrock `converse-stream` endpoint, save the
raw response bytes, and print the headers of each frame that is not a
`contentBlockDelta` event. The script signs with botocore SigV4. It works for a
model ID that holds a colon. The `curl --aws-sigv4` command does not.

Usage:

    uv run -q --no-project --with botocore python -I \
        docs/superpowers/probes/2026-12-15-sma-944-bedrock-stream-capture.py \
        <model-id> <request.json> <count>

Environment:

    AWS_PROFILE  profile for the credentials (default: maip-dev-admin)
    AWS_REGION   region (default: eu-central-1)
    PROBE_OUT    parent directory; each run makes a new private subdirectory
                 in it (default: a new private temporary directory)

Steps: one smoke call runs first. It must return HTTP 200 with a `messageStop`
frame. If not, the script exits with code 2 and makes no more calls. Then
`<count>` parallel calls run. Each call writes `r<i>.raw` and `r<i>.meta.json`.
The meta file holds `time`, `code`, `content-type` and `error` only. `error` is
the name of a transport or read error, or null. If the body ends early, the
raw file keeps the bytes received before the error.

The record of the SMA-944 probe is in `docs/runbooks/bedrock-live-capture.md`.

The script never prints credentials, response headers or error bodies. For
each frame it prints all eventstream header names, but only the values of the
four routing headers (`:message-type`, `:event-type`, `:exception-type` and
`:content-type`). For another header it prints the value type and length. It
prints the payload keys, never the payload values. The full frames stay in
`r<i>.raw` for the redaction step.
"""

import collections
import datetime
import http.client
import json
import os
import sys
import tempfile
import threading
import urllib.error
import urllib.parse
import urllib.request

import botocore.session
from botocore.auth import SigV4Auth
from botocore.awsrequest import AWSRequest
from botocore.eventstream import EventStreamBuffer

SMOKE_REQUEST = {
    "messages": [{"role": "user", "content": [{"text": "Say hi."}]}],
    "inferenceConfig": {"maxTokens": 16},
}


ROUTING_HEADERS = (":message-type", ":event-type", ":exception-type", ":content-type")


def safe_headers(headers):
    """Keep the routing header values. Replace every other value with its type and length."""
    shown = {}
    for name, value in headers.items():
        if name in ROUTING_HEADERS:
            shown[name] = value
        else:
            shown[name] = f"<{type(value).__name__}, {len(str(value))} chars>"
    return shown


def read_frames(data):
    """Return (frames, ok, trailing).

    A frame is (headers dict, payload keys list). `trailing` is the number of
    bytes after the last whole frame. A value above 0 means a cut-off stream.
    """
    frames = []
    pos = 0
    try:
        while len(data) - pos >= 4:
            total = int.from_bytes(data[pos:pos + 4], "big")
            if total < 16 or pos + total > len(data):
                break
            buf = EventStreamBuffer()
            buf.add_data(data[pos:pos + total])
            for event in buf:
                try:
                    payload = json.loads(event.payload)
                    keys = sorted(payload) if isinstance(payload, dict) else ["<not an object>"]
                except ValueError:
                    keys = ["<not json>"]
                frames.append((dict(event.headers), keys))
            pos += total
    except Exception:  # noqa: BLE001 - any decode error means "not eventstream"
        return frames, False, len(data) - pos
    return frames, bool(frames), len(data) - pos


def call(session_creds, region, url, model_body, out, name):
    """Make one signed call. Save the raw body. Return a result dict."""
    request = AWSRequest(
        method="POST",
        url=url,
        data=model_body,
        headers={
            "content-type": "application/json",
            "accept": "application/vnd.amazon.eventstream",
        },
    )
    SigV4Auth(session_creds, "bedrock", region).add_auth(request)
    sent = urllib.request.Request(
        url, data=model_body, headers=dict(request.headers), method="POST"
    )
    stamp = datetime.datetime.now(datetime.timezone.utc).isoformat()
    code, ctype, data, error = -1, None, b"", None
    try:
        with urllib.request.urlopen(sent, timeout=300) as resp:
            code, ctype = resp.status, resp.headers.get("content-type")
            data, error = read_body(resp)
    except urllib.error.HTTPError as err:
        code, ctype = err.code, err.headers.get("content-type")
        data, error = read_body(err)
    except Exception as err:  # noqa: BLE001
        error = type(err).__name__
    with open(os.path.join(out, name + ".raw"), "wb") as fh:
        fh.write(data)
    with open(os.path.join(out, name + ".meta.json"), "w") as fh:
        meta = {"time": stamp, "code": code, "content-type": ctype, "error": error}
        json.dump(meta, fh, indent=1)
    return {"code": code, "data": data, "error": error}


def read_body(resp):
    """Read the body in blocks. On a read failure, keep the bytes received so far.

    Return (bytes, error name or None). `read1` returns the data of each socket
    read, so a timeout or a reset loses no block that arrived before it. A
    body that ends early can raise `IncompleteRead`, which holds the bytes of
    the current read in `partial`. For a body with a `Content-Length`, `read1`
    can return empty bytes before the body is complete. The function then
    checks `length` (the bytes still declared) and returns `IncompleteBody`.
    """
    read = resp.read1 if hasattr(resp, "read1") else resp.read
    blocks = []
    try:
        while True:
            block = read(65536)
            if not block:
                missing = getattr(resp, "length", None)
                if missing:
                    return b"".join(blocks), "IncompleteBody"
                return b"".join(blocks), None
            blocks.append(block)
    except http.client.IncompleteRead as err:
        blocks.append(err.partial)
        return b"".join(blocks), type(err).__name__
    except Exception as err:  # noqa: BLE001
        return b"".join(blocks), type(err).__name__


def summarize(name, result):
    """Print one summary line and the non-delta frame headers. Return stop seen."""
    code, data = result["code"], result["data"]
    error = f" error {result['error']}" if result.get("error") else ""
    print(f"{name}: {code} {len(data)} bytes{error}", flush=True)
    frames, ok, trailing = read_frames(data)
    if not frames:
        print(f"{name}: not eventstream, {len(data)} bytes", flush=True)
        return False
    if not ok:
        print(f"{name}: decode failed after {len(frames)} whole frames", flush=True)
    if trailing:
        print(f"{name}: undecoded {trailing} bytes after the last whole frame", flush=True)
    kinds = collections.Counter(h.get(":message-type") for h, _ in frames)
    print(f"{name}: message-types {dict(kinds)}", flush=True)
    stop = False
    for headers, keys in frames:
        if headers.get(":event-type") == "contentBlockDelta":
            continue
        if headers.get(":event-type") == "messageStop":
            stop = True
        print(f"{name}: headers {safe_headers(headers)} payload-keys {keys}", flush=True)
    # A decode failure is never a stop, so the smoke gate fails on it.
    return stop and ok


def main():
    """Run the smoke call, then the burst."""
    if len(sys.argv) != 4:
        print(__doc__.split("Usage:")[1].split("Environment:")[0].strip())
        return 64
    model, request_path, count = sys.argv[1], sys.argv[2], int(sys.argv[3])
    os.umask(0o077)
    parent = os.environ.get("PROBE_OUT")
    if parent:
        os.makedirs(parent, mode=0o700, exist_ok=True)
    # A new subdirectory for each run, so a run never overwrites an earlier one.
    out = tempfile.mkdtemp(prefix="bedrock-probe-", dir=parent or None)
    profile = os.environ.get("AWS_PROFILE", "maip-dev-admin")
    region = os.environ.get("AWS_REGION", "eu-central-1")
    creds = botocore.session.Session(profile=profile).get_credentials()
    if creds is None:
        print("no credentials for the profile; stop")
        return 2
    creds = creds.get_frozen_credentials()
    with open(request_path, "rb") as fh:
        body = fh.read()
    quoted = urllib.parse.quote(model, safe="")
    url = f"https://bedrock-runtime.{region}.amazonaws.com/model/{quoted}/converse-stream"

    print(f"output directory: {out}", flush=True)
    smoke = call(creds, region, url, json.dumps(SMOKE_REQUEST).encode(), out, "smoke")
    smoke_stop = summarize("smoke", smoke)
    if smoke["code"] != 200 or not smoke_stop:
        print("smoke call failed (no HTTP 200 with messageStop); no burst; stop")
        return 2

    results = {}

    def worker(i):
        results[i] = call(creds, region, url, body, out, f"r{i}")

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(1, count + 1)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    for i in range(1, count + 1):
        if i in results:
            summarize(f"r{i}", results[i])
        else:
            print(f"r{i}: no result (the worker thread failed)", flush=True)
    print(f"output directory: {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
