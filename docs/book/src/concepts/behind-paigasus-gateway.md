# Run a Helikon agent behind the Paigasus gateway

The Paigasus gateway can stand between your clients and your agent. The client authenticates to the gateway. The gateway decides if the client can call the agent, and then calls the agent with a bearer value that only the gateway and the agent know. This page shows the agent side.

> **Status.** The gateway calls an agent over [AG-UI](https://docs.ag-ui.com/). The server in "A complete server" serves the Helikon runs routes, not AG-UI. So you can protect and probe it, and you can call it directly, but the gateway cannot run it. For the gateway, use the AG-UI server; see [The AG-UI server](#the-ag-ui-server).

## What the agent must do

- **Check the bearer value.** The gateway sends `Authorization: Bearer <value>`. The agent refuses each other request.
- **Answer a health probe with no credential.** The probe of the gateway is a GET without the bearer value.
- **Expect no caller identity.** The gateway sends no user, no organization and no key id. The agent cannot tell two callers apart. Do not use a header as an identity.

`BearerAuth` and `GET /healthz` do the first two parts. `paigasus-helikon-runtime-axum` and `paigasus-helikon-runtime-actix` have them with the same names and the same answers.

## A complete server

```rust,ignore
{{#include ../../../../crates/paigasus-helikon-runtime-axum/examples/bearer_server.rs:22:}}
```

This is the example `bearer_server` of `paigasus-helikon-runtime-axum`. It listens on the loopback address. In a container, listen on `0.0.0.0:8080`.

## The AG-UI server

`AgentCoreServer::agui_route` of `paigasus-helikon-runtime-agentcore` serves AG-UI 1.0 on a path of your choice. It takes the same `BearerAuth`, and it adds `GET /healthz`:

```rust,ignore
let auth = BearerAuth::from_file("/run/secrets/agent-bearer")?;
let app = server.agui_route("/ag-ui").auth(Arc::new(auth)).router();
```

The example `agui_server` of that crate is a complete server. It reads the same variables as `bearer_server`. [Runtimes](./runtimes.md) tells you what the server does with each request field.

Only one router in an app can have `GET /healthz`: axum panics at start if two routers that you merge have it. To merge a second AG-UI router, call `.without_health_route()` on it.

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
cargo run -p paigasus-helikon-runtime-axum --example bearer_server
```

In a deployment, mount the value as a file and set `AGENT_BEARER_FILE` to its path. A newline at the end of the file is permitted. The file holds the value alone, without the word `Bearer`.

If the file is missing, or if the value is empty, the program stops with an error. The server does not start without protection. The server reads the value one time, so restart it after a change.

## Check the server

The server uses the shell in which you started it. Open a second shell and set `AGENT_BEARER` to the same value there.

```sh
curl http://localhost:8080/healthz
# {"status":"ok"}

curl -i http://localhost:8080/agents
# HTTP/1.1 401 Unauthorized

curl -H "Authorization: Bearer $AGENT_BEARER" http://localhost:8080/agents
# [{"name":"echo","description":"Echoes the caller's input back as an assistant message."}]
```

The body of `/healthz` is always the same. It names no agent and no version.

Use TLS between the gateway and the agent. The bearer value is readable on a connection without TLS.

## Register the agent

You register an agent in Paigasus, not in Helikon. The registration of external agents is not in a Paigasus release yet, so this page gives the values and no command:

| Value | What to give |
| --- | --- |
| Label | The name in the gateway path `/agents/{label}`: 1 to 64 characters from `A-Z`, `a-z`, `0-9`, `_` and `-`. It cannot change later |
| URL | The full URL of the AG-UI endpoint, with no query, fragment or user info. The gateway sends its POST to exactly this URL |
| Protocol | AG-UI |
| Health path | `/healthz` |
| Credential | The bearer value. Paigasus seals it and does not show it again |

A change of the URL removes the credential, so give the credential again with the new URL.

## Sessions

The bearer layer inserts no `Principal`, because all requests come from one caller: the gateway. A direct request to the runs routes with `X-Session-Id` thus gets `403 Forbidden`. If one shared session namespace is correct for your deployment, call `.allow_unbound_sessions()` on the builder. See [Session affinity](./axum-server.md#session-affinity).
