# SMA-1068: A2A stream frames are JSON-RPC responses

Rule: A2A 0.3.0, section 3.3.1. Each SSE `data` field is a
`SendStreamingMessageResponse`.

## Change

`src/a2a/rpc.rs`, `sse_for_task`: put each stored payload in
`JsonRpcResponse::result` with the id of the current request. Do this when the
server sends the frame. The stored event log does not change.

## Steps

1. Change the two stream tests to the new shape. Add a test for the
   resubscribe id and for the stored log. See them fail.
2. Add a test that reads a stream with the official Python SDK
   (`a2a-sdk==0.3.26`). CI has no Python test job, so the test runs only with
   `HELIKON_A2A_SDK_IT=1`. See it fail.
3. Make the change. See the tests pass.
4. Update the README, the book and the CHANGELOG files. Mark the change as
   breaking (`fix(runtime-agentcore)!`).
