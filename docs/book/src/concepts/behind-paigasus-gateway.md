# Run a Helikon agent behind the Paigasus gateway

The Paigasus gateway can stand between your clients and your agent. The client authenticates to the gateway. The gateway decides if the client can call the agent, and then calls the agent with a bearer value that only the gateway and the agent know. This page shows the agent side.

> **Status.** The gateway calls an agent over [AG-UI](https://docs.ag-ui.com/). The server in "A complete server" serves AG-UI 1.0, so the gateway can run it. The runs servers of `paigasus-helikon-runtime-axum` and `paigasus-helikon-runtime-actix` do not serve AG-UI, so the gateway cannot run them; see [Servers with the runs routes](#servers-with-the-runs-routes).

## What the agent must do

- **Check the bearer value.** The gateway sends `Authorization: Bearer <value>`. The agent refuses each other request.
- **Answer a health probe with no credential.** The probe of the gateway is a GET without the bearer value.
- **Expect no caller identity.** The gateway sends no user, no organization and no key id. The agent cannot tell two callers apart. Do not use a header as an identity.

`BearerAuth` and `GET /healthz` do the first two parts. `AgentCoreServer::agui_route` of `paigasus-helikon-runtime-agentcore` takes the layer and adds the route.

## A complete server

```rust,ignore
{{#include ../../../../crates/paigasus-helikon-runtime-agentcore/examples/agui_server.rs:56:}}
```

This is the example `agui_server` of `paigasus-helikon-runtime-agentcore`. Its model is offline, so it needs no key and no network. It listens on the loopback address. In a container, give `0.0.0.0:8080` as the first argument.

The start of `main` and its last lines are the part for the gateway. The model, the tools and the permission policy are there only to give the server something to run.

## The AG-UI server

`AgentCoreServer::agui_route` serves AG-UI 1.0 on a path of your choice. It takes a `BearerAuth`, and it adds `GET /healthz` outside the authentication:

```rust,ignore
let auth = BearerAuth::from_file("/run/secrets/agent-bearer")?;
let app = server
    .agui_route("/ag-ui")
    .auth(Arc::new(auth))
    .marker_route(true)
    .router();
```

`.marker_route(true)` adds `GET /.well-known/paigasus-helikon.json`, also outside the authentication. A tool that looks for the framework of an agent can then see that this agent uses Helikon. The route is off by default for `agui_route`. The document is a hint, not proof: each server can send the same document. See [Framework markers](./runtimes.md#framework-markers).

[Runtimes](./runtimes.md) tells you what the server does with each request field.

Only one router in an app can have `GET /healthz`: axum panics at start if two routers that you merge have it. To merge a second AG-UI router, call `.without_health_route()` on it. The marker route has the same limit, so call `.marker_route(true)` on one router only.

## Tool approvals

The AG-UI server can stop a run and wait for an approval; see [Runtimes](./runtimes.md). Behind the gateway, all requests come from one caller, so the agent cannot check who approves:

- Each caller that knows the thread id and the interrupt id can approve the call.
- A client that lost the end of the run cannot get the interrupt id again. It gets `409` with the code `PENDING_INTERRUPTS`, until the interrupt expires or the client uses a new thread.
- One client can fill the in-memory store and so remove the open interrupts of all others. Their tools do not run. Limit the requests of each client in front of the agent.
- The event `TOOL_CALL_ARGS` has the raw arguments, also when `metadata` has `"helikon:redacted": true`. Think of this before you log the stream.

Do not write an `AuthLayer` that sets one common `Principal` for all requests of the gateway. A second person then needs only the thread id to get the interrupt id and to approve.

Decide in the gateway who can call the agent, and use approvals only if each of these callers can approve.

## Make the bearer value

Use a long random value, and use a different value for each agent:

```sh
AGENT_BEARER="$(openssl rand -hex 32)"
export AGENT_BEARER
cargo run -p paigasus-helikon-runtime-agentcore --example agui_server --features ag-ui
```

In a deployment, mount the value as a file and set `AGENT_BEARER_FILE` to its path. A newline at the end of the file is permitted. The file holds the value alone, without the word `Bearer`.

If the file is missing, or if the value is empty, the program stops with an error. The server does not start without protection. The server reads the value one time, so restart it after a change.

## Check the server

The server uses the shell in which you started it. Open a second shell and set `AGENT_BEARER` to the same value there.

```sh
curl http://localhost:8080/healthz
# {"status":"ok"}

curl http://localhost:8080/.well-known/paigasus-helikon.json
# {"framework":"helikon","version":"<version>"}

curl -i -X POST http://localhost:8080/ag-ui -H 'content-type: application/json' -d '{}'
# HTTP/1.1 401 Unauthorized

curl -N -X POST http://localhost:8080/ag-ui \
  -H "Authorization: Bearer $AGENT_BEARER" \
  -H 'content-type: application/json' \
  -d '{
    "threadId": "thread-123",
    "runId": "run-456",
    "messages": [{"id": "msg-1", "role": "user", "content": "What is 2 + 3?"}]
  }'
# data: {"protocolVersion":"1.0","runId":"run-456","threadId":"thread-123","type":"RUN_STARTED"}
# ...
# data: {"content":"5","messageId":"msg-...-1","toolCallId":"call_0","type":"TOOL_CALL_RESULT"}
# ...
# data: {"runId":"run-456","threadId":"thread-123","type":"RUN_FINISHED"}
```

The last answer is an SSE stream of AG-UI events. This page shows three of its lines. `<version>` is the version of `paigasus-helikon-core` in your build.

The body of `/healthz` is always the same. It names no agent and no version. The marker document names the framework and its version, and no agent.

Use TLS between the gateway and the agent. The bearer value is readable on a connection without TLS.

## Register the agent

You register an agent in Paigasus, not in Helikon. Use the agents console of Paigasus. You need the permission to manage external agents in the organization.

1. Open the page **Agents** of your organization.
2. In the section **External agents**, select **Register external agent**.
3. Fill in the form. The table gives the value for each field.
4. Select **Register agent**.

| Field | What to give |
| --- | --- |
| Label | The name in the gateway path `/agents/{label}`: 1 to 64 letters, digits, underscores or hyphens. The labels `mcp`, `inbox-run` and `approvals` are reserved. It cannot change later |
| Protocol | The form shows AG-UI. There is nothing to select |
| URL | The full address of the AG-UI endpoint, for example `https://HOST/ag-ui`. It starts with `http` or `https` and has no user name, password, query or fragment. Do not put a secret in it |
| Credential (optional) | The bearer value alone, without the word `Bearer`: 1 to 4,096 characters with no space. The console does not show it again |
| Description (optional) | At most 512 characters on one line |
| Entry paths | Select **Interactive**. With no entry path, the gateway permits no call to the agent |
| Permit messages with the role system or developer from a caller | Your decision. It is off by default |
| Health path (optional) | `/healthz` |

You give the credential in the field **Credential (optional)** of this form. Each submit empties the field, so enter the value again after a refused submit. If the form has no such field, the operator did not set up credentials for external agents. The gateway then calls the agent with no credential, and this server answers `401`.

The page of the agent then shows the credential as **Set**, and the gateway route. The gateway runs the agent at `POST /agents/{label}/ag-ui`. The section **Observed state** shows the result of the health probe. In the section **Who can call this agent**, give access to the callers.

To change the credential later, use the section **Credential** on the page of the agent. `BearerAuth` accepts one value, so the agent cannot accept the old and the new value at the same time. Calls of the gateway get `401` until the agent and the gateway have the same value.

The stored credential does not move to a new URL. When you change the URL, the form asks you to enter a new credential or to remove the stored one.

## Sessions

The AG-UI server keeps no conversation between two requests. An AG-UI client sends the full conversation with each request, so each request gets a new session. See [Runtimes](./runtimes.md). An open tool approval is the exception: the server keeps it for its thread; see [Tool approvals](#tool-approvals).

## Servers with the runs routes

The servers of `paigasus-helikon-runtime-axum` and `paigasus-helikon-runtime-actix` have `BearerAuth` and `GET /healthz` too, with the same names and the same answers. You can protect them, probe them and call them directly. The gateway cannot run them, because they do not serve AG-UI. The example `bearer_server` of `paigasus-helikon-runtime-axum` is such a server.

The bearer layer inserts no `Principal`. A direct request to the runs routes with `X-Session-Id` thus gets `403 Forbidden`. If one shared session namespace is correct for your deployment, call `.allow_unbound_sessions()` on the builder. See [Session affinity](./axum-server.md#session-affinity).
