"""Read one A2A 0.3 stream with the client of the official A2A Python SDK.

Usage: sdk_client.py <base url>

The script prints one line for each event. It builds the artifacts from the frames with
the function of the SDK, and prints one line for each artifact. It exits 0 only when the
stream has a final status update with the state `completed`, and at least one artifact,
and each artifact has text.
"""

import asyncio
import json
import sys
import uuid

import httpx
from a2a.client import A2ACardResolver, ClientConfig, ClientFactory
from a2a.types import (
    Message,
    Part,
    Role,
    Task,
    TaskArtifactUpdateEvent,
    TaskState,
    TaskStatus,
    TaskStatusUpdateEvent,
    TextPart,
)
from a2a.utils import append_artifact_to_task


async def main(base_url: str) -> int:
    # `trust_env=False`: the server is local, so no proxy applies.
    async with httpx.AsyncClient(timeout=30, trust_env=False) as http:
        card = await A2ACardResolver(http, base_url).get_agent_card()
        client = ClientFactory(ClientConfig(streaming=True, httpx_client=http)).create(card)
        message = Message(
            role=Role.user,
            parts=[Part(root=TextPart(text="hi"))],
            message_id=str(uuid.uuid4()),
        )
        last = None
        built = Task(id="t", context_id="c", status=TaskStatus(state=TaskState.working))
        async for task, update in client.send_message(message):
            last = update
            detail = ""
            if isinstance(update, TaskStatusUpdateEvent):
                detail = f" state={update.status.state.value} final={update.final}"
            if isinstance(update, TaskArtifactUpdateEvent):
                # The client keeps the artifact of the frame in its own task, and changes it.
                append_artifact_to_task(built, update.model_copy(deep=True))
            print(f"event {type(update).__name__} task={task.id}{detail}")

    texts = [
        (artifact.artifact_id, "".join(part.root.text for part in artifact.parts))
        for artifact in built.artifacts or []
    ]
    for artifact in texts:
        print(f"artifact {json.dumps(artifact)}")
    if not texts or not all(text for _, text in texts):
        print("an artifact has no text, or the stream has no artifact")
        return 1

    if (
        isinstance(last, TaskStatusUpdateEvent)
        and last.final
        and last.status.state.value == "completed"
    ):
        print("complete stream read")
        return 0
    print(f"the stream did not end with a final completed status: {last!r}")
    return 1


if __name__ == "__main__":
    sys.exit(asyncio.run(main(sys.argv[1])))
