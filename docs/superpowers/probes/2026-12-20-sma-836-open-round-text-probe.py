"""SMA-836 probe: is text after a tool call in one assistant turn accepted?

Bedrock (Converse):  AWS credentials in the environment, then
    uv run --with boto3 python <this file> bedrock
Anthropic (Messages): ANTHROPIC_API_KEY in the environment, then
    python3 <this file> anthropic

The script prints one line for each model and shape. It prints no secret.
"""

import json
import os
import sys
import urllib.error
import urllib.request

BEDROCK_MODELS = [
    "us.anthropic.claude-sonnet-4-6",
    "us.anthropic.claude-sonnet-5-5",
    "us.anthropic.claude-haiku-4-5-20251001-v1:0",
    "us.amazon.nova-lite-v1:0",
    "us.amazon.nova-pro-v1:0",
]
ANTHROPIC_MODELS = ["claude-sonnet-4-6", "claude-sonnet-5-5", "claude-haiku-4-5"]

IDS = {
    "t1": "toolu_01A09q90qw90lq917835lq9",
    "t2": "toolu_01B09q90qw90lq917835lq8",
    "t3": "toolu_01C09q90qw90lq917835lq7",
}
Q = ("user", ["ping three hosts"])
# "tN" is a tool use, "rN" its result, other strings are text.
SHAPES = {
    "today_mixed": [Q, ("assistant", ["t1", "t2"]), ("user", ["r1"]),
                    ("assistant", ["One more.", "t3"]), ("user", ["r2", "r3"])],
    "today_text_only": [Q, ("assistant", ["t1", "t2"]), ("user", ["r1"]),
                        ("assistant", ["One more."]), ("user", ["r2"])],
    "join_mixed": [Q, ("assistant", ["t1", "t2", "One more.", "t3"]),
                   ("user", ["r1", "r2", "r3"])],
    "join_text_only": [Q, ("assistant", ["t1", "t2", "One more."]),
                       ("user", ["r1", "r2"])],
    "text_first": [Q, ("assistant", ["One more.", "t1", "t2", "t3"]),
                   ("user", ["r1", "r2", "r3"])],
}


def block(part, api):
    if part in IDS:
        if api == "bedrock":
            return {"toolUse": {"toolUseId": IDS[part], "name": "ping", "input": {}}}
        return {"type": "tool_use", "id": IDS[part], "name": "ping", "input": {}}
    if part[0] == "r" and "t" + part[1:] in IDS:
        call_id = IDS["t" + part[1:]]
        if api == "bedrock":
            return {"toolResult": {"toolUseId": call_id, "content": [{"text": "pong"}]}}
        return {"type": "tool_result", "tool_use_id": call_id, "content": "pong"}
    return {"text": part} if api == "bedrock" else {"type": "text", "text": part}


def messages(shape, api):
    return [{"role": r, "content": [block(p, api) for p in parts]} for r, parts in shape]


def run_bedrock():
    import boto3

    client = boto3.client("bedrock-runtime", region_name=os.environ.get("AWS_DEFAULT_REGION", "us-east-1"))
    tools = {"tools": [{"toolSpec": {"name": "ping", "description": "Ping a host",
                                     "inputSchema": {"json": {"type": "object", "properties": {}}}}}]}
    for model in BEDROCK_MODELS:
        for name, shape in SHAPES.items():
            try:
                out = client.converse(modelId=model, messages=messages(shape, "bedrock"),
                                      toolConfig=tools, inferenceConfig={"maxTokens": 64})
                print(f"{model} | {name} | ACCEPTED | {out['stopReason']}")
            except Exception as e:  # the error text is the result
                print(f"{model} | {name} | ERROR | {str(e)[:300]}")


def run_anthropic():
    for model in ANTHROPIC_MODELS:
        for name, shape in SHAPES.items():
            body = {"model": model, "max_tokens": 64, "messages": messages(shape, "anthropic"),
                    "tools": [{"name": "ping", "description": "Ping a host",
                               "input_schema": {"type": "object", "properties": {}}}]}
            req = urllib.request.Request(
                "https://api.anthropic.com/v1/messages", data=json.dumps(body).encode(),
                headers={"x-api-key": os.environ["ANTHROPIC_API_KEY"],
                         "anthropic-version": "2023-06-01", "content-type": "application/json"})
            try:
                with urllib.request.urlopen(req) as r:
                    print(f"{model} | {name} | ACCEPTED | {json.load(r)['stop_reason']}")
            except urllib.error.HTTPError as e:
                print(f"{model} | {name} | HTTP {e.code} | {e.read().decode()[:300]}")
            except urllib.error.URLError as e:  # no HTTP response at all
                print(f"{model} | {name} | TRANSPORT ERROR | {e.reason}")


if __name__ == "__main__":
    {"bedrock": run_bedrock, "anthropic": run_anthropic}[sys.argv[1]]()
