// Runs two turns against `agui_server.rs` with the official AG-UI client, and checks them.
//
//   npm install --no-save @ag-ui/client@1
//   node agui_client.mjs http://127.0.0.1:8080/ag-ui   # with AGENT_BEARER of the server
//
// The client checks each event against the AG-UI schema and checks the event order. A
// wrong event makes `runAgent` fail.
import assert from "node:assert/strict";
import { EventType, HttpAgent } from "@ag-ui/client";

const url = process.argv[2] ?? "http://127.0.0.1:8080/ag-ui";
const agent = new HttpAgent({
  url,
  threadId: `thread-${Date.now()}`,
  headers: { Authorization: `Bearer ${process.env.AGENT_BEARER}` },
});
const known = new Set(Object.values(EventType));

for (const [question, answer] of [
  ["What is 2 + 3?", "The sum is 5."],
  ["And 4 + 5 + 6?", "The sum is 15."],
]) {
  agent.addMessage({ id: crypto.randomUUID(), role: "user", content: question });
  const types = [];
  await agent.runAgent({}, {
    onEvent: ({ event }) => {
      assert.ok(known.has(event.type), `unknown event ${event.type}`);
      types.push(event.type);
    },
  });
  console.log(types.join(" "));
  assert.equal(types[0], "RUN_STARTED");
  assert.equal(types.at(-1), "RUN_FINISHED");
  assert.equal(agent.messages.at(-1).content, answer);
}

// Two turns: each has a question, a tool call, its result and an answer.
const roles = agent.messages.map((m) => m.role);
const turn = ["user", "assistant", "tool", "assistant"];
assert.deepEqual(roles, [...turn, ...turn]);
assert.equal(new Set(agent.messages.map((m) => m.id)).size, 8, "message ids repeat");
const calls = agent.messages.flatMap((m) => m.toolCalls ?? []);
assert.equal(new Set(calls.map((c) => c.id)).size, 2, "tool call ids repeat");
console.log("ok");
