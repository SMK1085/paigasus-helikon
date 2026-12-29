// Runs turns against `agui_server.rs` with the official AG-UI client, and checks them.
// Two turns need no approval. In two more, a tool call is approved and denied.
//
//   npm install --no-save @ag-ui/client@1
//   node agui_client.mjs http://127.0.0.1:8080/ag-ui   # with AGENT_BEARER of the server
//
// The client checks each event against the AG-UI schema and checks the event order. A
// wrong event makes `runAgent` fail.
import assert from "node:assert/strict";
import { buildResumeArray, EventType, HttpAgent } from "@ag-ui/client";

const url = process.argv[2] ?? "http://127.0.0.1:8080/ag-ui";
const agent = new HttpAgent({
  url,
  threadId: `thread-${Date.now()}`,
  headers: { Authorization: `Bearer ${process.env.AGENT_BEARER}` },
});
const known = new Set(Object.values(EventType));

// One run, with a new user message or with the answers for the open interrupts.
async function run(question, parameters = {}) {
  if (question) {
    agent.addMessage({ id: crypto.randomUUID(), role: "user", content: question });
  }
  const types = [];
  await agent.runAgent(parameters, {
    onEvent: ({ event }) => {
      assert.ok(known.has(event.type), `unknown event ${event.type}`);
      types.push(event.type);
    },
  });
  console.log(types.join(" "));
  assert.equal(types[0], "RUN_STARTED");
  assert.equal(types.at(-1), "RUN_FINISHED");
}

for (const [question, answer] of [
  ["What is 2 + 3?", "The result is 5."],
  ["And 4 + 5 + 6?", "The result is 15."],
]) {
  await run(question);
  assert.deepEqual(agent.pendingInterrupts, []);
  assert.equal(agent.messages.at(-1).content, answer);
}

// Two turns: each has a question, a tool call, its result and an answer.
const roles = agent.messages.map((m) => m.role);
const turn = ["user", "assistant", "tool", "assistant"];
assert.deepEqual(roles, [...turn, ...turn]);
assert.equal(new Set(agent.messages.map((m) => m.id)).size, 8, "message ids repeat");
const calls = agent.messages.flatMap((m) => m.toolCalls ?? []);
assert.equal(new Set(calls.map((c) => c.id)).size, 2, "tool call ids repeat");

// The tool `reset` needs an approval: the run ends, and `resume` continues it.
for (const [approved, answer] of [
  [true, /^The result is 0\.$/],
  [false, /permission denied/],
]) {
  await run("Please reset.");
  const [interrupt, ...others] = agent.pendingInterrupts;
  assert.equal(others.length, 0);
  assert.equal(interrupt.reason, "tool_call");
  assert.equal(interrupt.metadata.tool_name, "reset");
  const call = agent.messages.at(-1).toolCalls.at(-1);
  assert.equal(interrupt.toolCallId, call.id);

  const resume = buildResumeArray(agent.pendingInterrupts, {
    [interrupt.id]: { status: "resolved", payload: { approved } },
  });
  await run(null, { resume });
  assert.deepEqual(agent.pendingInterrupts, []);
  assert.equal(agent.messages.at(-2).toolCallId, call.id);
  assert.match(agent.messages.at(-1).content, answer);
}
console.log("ok");
