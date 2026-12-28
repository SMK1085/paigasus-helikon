"""Write the request bodies of the SMA-859 probes to requests/."""
import json
import pathlib

OUT = pathlib.Path(__file__).parent / "requests"
DESC = "Get the current weather for a city."
SCHEMA = {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}
SINGLE = "What is the weather in Berlin?"
PARALLEL = "Get the weather in Berlin and the weather in Paris. Call the tool for both cities in one turn."


def anthropic(prompt):
    return {
        "model": "claude-haiku-5-5", "max_tokens": 512, "stream": True,
        "tools": [{"name": "get_weather", "description": DESC, "input_schema": SCHEMA}],
        "messages": [{"role": "user", "content": prompt}],
    }


def bedrock(prompt):
    return {
        "messages": [{"role": "user", "content": [{"text": prompt}]}],
        "toolConfig": {"tools": [{"toolSpec": {
            "name": "get_weather", "description": DESC, "inputSchema": {"json": SCHEMA}}}]},
        "inferenceConfig": {"maxTokens": 512},
    }


def chat(model, prompt):
    return {
        "model": model, "stream": True, "stream_options": {"include_usage": True},
        "tools": [{"type": "function", "function": {
            "name": "get_weather", "description": DESC, "parameters": SCHEMA}}],
        "messages": [{"role": "user", "content": prompt}],
    }


def responses(model, prompt):
    return {
        "model": model, "stream": True, "store": False,
        "tools": [{"type": "function", "name": "get_weather", "description": DESC,
                   "parameters": SCHEMA}],
        "input": prompt,
    }


def write(name, body):
    (OUT / f"{name}.json").write_text(json.dumps(body, indent=1) + "\n")


write("anthropic_single", anthropic(SINGLE))
write("openai_chat_single", chat("gpt-5.4-mini", SINGLE))
for run in (1, 2, 3):
    write(f"anthropic_parallel_{run}", anthropic(PARALLEL))
    write(f"bedrock_parallel_{run}", bedrock(PARALLEL))
for run, model in enumerate(("gpt-5.4-mini", "gpt-5.5", "gpt-4.1-mini"), 1):
    write(f"openai_chat_parallel_{run}", chat(model, PARALLEL))
    write(f"openai_responses_parallel_{run}", responses(model, PARALLEL))
